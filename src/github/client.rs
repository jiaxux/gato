//! Thin typed GitHub HTTP client built on the already-present `reqwest`.
//!
//! This is the single surface for talking to `api.github.com`. It owns the
//! base URL, the standard headers, and the mapping from HTTP responses to the
//! typed [`GitHubError`] taxonomy. Only unauthenticated public reads (such as
//! the update check) are wired up today via [`GitHubClient::unauthenticated`].

use percent_encoding::{utf8_percent_encode, AsciiSet, CONTROLS, NON_ALPHANUMERIC};
use reqwest::header::{HeaderMap, HeaderName, HeaderValue, ACCEPT};
use reqwest::StatusCode;

/// Characters to percent-encode inside a single URL path segment (a release
/// tag). Encodes the path separator and other reserved/query characters while
/// leaving unreserved ones like `.`, `-`, `_` intact.
const TAG_SEGMENT: &AsciiSet = &CONTROLS
    .add(b'/')
    .add(b' ')
    .add(b'?')
    .add(b'#')
    .add(b'%')
    .add(b'&')
    .add(b'+');
/// Encode a search `q` value: encode everything non-alphanumeric (spaces,
/// `:`, etc.) so the qualifier syntax (`topic:aoe-plugin fork:false`) survives
/// into the query string intact.
const QUERY_VALUE: &AsciiSet = NON_ALPHANUMERIC;

use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};
use std::path::Path;
use std::process::Command;
use std::time::Duration;

use crate::github::error::{GitHubError, Result};

/// Configuration for constructing a [`GitHubClient`].
#[derive(Debug, Clone)]
pub struct GitHubClientConfig {
    /// API base, normally `https://api.github.com`. Overridable for tests.
    pub api_base: String,
    pub user_agent: String,
    pub timeout: Duration,
}

/// A configured GitHub HTTP client.
pub struct GitHubClient {
    http: reqwest::Client,
    api_base: String,
}

/// A GitHub release.
#[derive(Debug, Clone, Deserialize)]
pub struct GitHubRelease {
    pub tag_name: String,
    #[serde(default)]
    pub body: Option<String>,
    pub published_at: Option<String>,
    /// A draft (unpublished) release. Excluded from a public list, but kept here
    /// so the changelog can filter defensively.
    #[serde(default)]
    pub draft: bool,
    /// A prerelease (alpha/beta/rc). `releases/latest` excludes these; the list
    /// endpoint does not, so the changelog filters them to match the stable
    /// channel the update path tracks.
    #[serde(default)]
    pub prerelease: bool,
    /// Release assets (downloadable binaries). Empty for the update check; used
    /// by plugin install to fetch a release-binary worker.
    #[serde(default)]
    pub assets: Vec<GitHubAsset>,
}

/// The result of comparing two commits (`/compare/{base}...{head}`). Only the
/// fields the changelog needs are deserialized.
#[derive(Debug, Clone, Deserialize)]
pub struct GitHubCompare {
    /// `ahead`, `behind`, `diverged`, or `identical`.
    pub status: String,
    /// Total commits between base and head. May exceed `commits.len()` because
    /// the compare endpoint caps the returned list at 250.
    #[serde(default)]
    pub total_commits: u64,
    #[serde(default)]
    pub commits: Vec<GitHubCompareCommit>,
}

/// One commit in a compare result.
#[derive(Debug, Clone, Deserialize)]
pub struct GitHubCompareCommit {
    pub sha: String,
    #[serde(default)]
    pub html_url: String,
    pub commit: GitHubCommitInner,
}

/// The commit metadata nested under a compare commit.
#[derive(Debug, Clone, Deserialize)]
pub struct GitHubCommitInner {
    #[serde(default)]
    pub message: String,
}

/// A single downloadable asset attached to a release.
#[derive(Debug, Clone, Deserialize)]
pub struct GitHubAsset {
    pub name: String,
    pub browser_download_url: String,
}

/// A repository returned by the search API (the subset plugin discovery shows).
#[derive(Debug, Clone, Deserialize)]
pub struct GitHubRepo {
    /// `owner/repo`.
    pub full_name: String,
    #[serde(default)]
    pub html_url: String,
    #[serde(default)]
    pub description: Option<String>,
    #[serde(default)]
    pub stargazers_count: u64,
    #[serde(default)]
    pub topics: Vec<String>,
}

#[derive(Deserialize)]
struct SearchReposResponse {
    #[serde(default)]
    items: Vec<GitHubRepo>,
}

#[derive(Deserialize)]
struct ApiErrorBody {
    message: Option<String>,
}

impl GitHubClient {
    /// Client for public, unauthenticated requests.
    pub fn unauthenticated(config: GitHubClientConfig) -> Result<Self> {
        let mut headers = HeaderMap::new();
        headers.insert(
            ACCEPT,
            HeaderValue::from_static("application/vnd.github+json"),
        );
        headers.insert(
            HeaderName::from_static("x-github-api-version"),
            HeaderValue::from_static("2022-11-28"),
        );

        let http = reqwest::Client::builder()
            .user_agent(config.user_agent)
            .timeout(config.timeout)
            .default_headers(headers)
            .build()
            .map_err(GitHubError::Http)?;

        Ok(Self {
            http,
            api_base: config.api_base.trim_end_matches('/').to_string(),
        })
    }

    /// `GET /repos/{owner}/{repo}/releases?per_page={per_page}`
    pub async fn list_releases(
        &self,
        owner: &str,
        repo: &str,
        per_page: u8,
    ) -> Result<Vec<GitHubRelease>> {
        let owner = utf8_percent_encode(owner, TAG_SEGMENT);
        let repo = utf8_percent_encode(repo, TAG_SEGMENT);
        let url = format!(
            "{}/repos/{}/{}/releases?per_page={}",
            self.api_base, owner, repo, per_page
        );
        self.send_json(self.http.get(url)).await
    }

    /// `GET /repos/{owner}/{repo}/compare/{base}...{head}`
    ///
    /// Returns the commits on `head` that are not on `base`, base-exclusive and
    /// head-inclusive. The endpoint caps the returned list at 250 commits, so
    /// `total_commits` may exceed `commits.len()`; callers mark truncation off
    /// that gap. A ref containing `/` (a branch like `release/1.x`) is encoded so
    /// it stays one path segment.
    pub async fn compare_commits(
        &self,
        owner: &str,
        repo: &str,
        base: &str,
        head: &str,
    ) -> Result<GitHubCompare> {
        let owner = utf8_percent_encode(owner, TAG_SEGMENT);
        let repo = utf8_percent_encode(repo, TAG_SEGMENT);
        let base = utf8_percent_encode(base, TAG_SEGMENT);
        let head = utf8_percent_encode(head, TAG_SEGMENT);
        let url = format!(
            "{}/repos/{}/{}/compare/{}...{}",
            self.api_base, owner, repo, base, head
        );
        self.send_json(self.http.get(url)).await
    }

    /// `GET /repos/{owner}/{repo}/releases/latest`
    pub async fn latest_release(&self, owner: &str, repo: &str) -> Result<GitHubRelease> {
        let owner = utf8_percent_encode(owner, TAG_SEGMENT);
        let repo = utf8_percent_encode(repo, TAG_SEGMENT);
        let url = format!("{}/repos/{}/{}/releases/latest", self.api_base, owner, repo);
        self.send_json(self.http.get(url)).await
    }

    /// `GET /repos/{owner}/{repo}/releases/tags/{tag}`
    pub async fn release_by_tag(
        &self,
        owner: &str,
        repo: &str,
        tag: &str,
    ) -> Result<GitHubRelease> {
        // A tag like `release/1.2.3` is valid and must not split into extra path
        // segments, or the API 404s on a real tag.
        let owner = utf8_percent_encode(owner, TAG_SEGMENT);
        let repo = utf8_percent_encode(repo, TAG_SEGMENT);
        let tag = utf8_percent_encode(tag, TAG_SEGMENT);
        let url = format!(
            "{}/repos/{}/{}/releases/tags/{}",
            self.api_base, owner, repo, tag
        );
        self.send_json(self.http.get(url)).await
    }

    /// `GET /search/repositories?q={query}&sort=stars&order=desc`
    ///
    /// Unauthenticated search is heavily rate limited (about 10 requests per
    /// minute per IP); a 403/429 surfaces as [`GitHubError::RateLimited`] so the
    /// caller can say so plainly rather than reporting a generic API error.
    pub async fn search_repositories(&self, query: &str, per_page: u8) -> Result<Vec<GitHubRepo>> {
        let q = utf8_percent_encode(query, QUERY_VALUE);
        let url = format!(
            "{}/search/repositories?q={q}&sort=stars&order=desc&per_page={per_page}",
            self.api_base
        );
        let response: SearchReposResponse = self.send_json(self.http.get(url)).await?;
        Ok(response.items)
    }

    /// Fetch a single file's raw contents via the contents API (`Accept:
    /// application/vnd.github.raw`). Used to read a plugin's `aoe-plugin.toml`
    /// for the details view without cloning. `reference` pins the branch, tag,
    /// or commit (`?ref=`); `None` reads the repo's default branch.
    pub async fn get_repo_file(
        &self,
        owner: &str,
        repo: &str,
        path: &str,
        reference: Option<&str>,
    ) -> Result<String> {
        let owner = utf8_percent_encode(owner, TAG_SEGMENT);
        let repo = utf8_percent_encode(repo, TAG_SEGMENT);
        // Encode each path segment separately so nested paths like
        // `dir/sub/aoe-plugin.toml` preserve `/` separators rather than
        // becoming `%2F` (which GitHub's Contents API 404s on).
        let encoded_path = encode_repo_path(path);
        let mut url = format!(
            "{}/repos/{}/{}/contents/{}",
            self.api_base, owner, repo, encoded_path
        );
        if let Some(reference) = reference {
            url.push_str("?ref=");
            url.extend(utf8_percent_encode(reference, TAG_SEGMENT));
        }
        self.send_text(self.http.get(url).header(
            ACCEPT,
            HeaderValue::from_static("application/vnd.github.raw"),
        ))
        .await
    }

    async fn send_json<T: DeserializeOwned>(&self, request: reqwest::RequestBuilder) -> Result<T> {
        let response = request.send().await.map_err(classify_transport_error)?;
        let status = response.status();
        if status.is_success() {
            return response.json::<T>().await.map_err(GitHubError::Decode);
        }
        let headers = response.headers().clone();
        let body = response.text().await.unwrap_or_default();
        Err(classify_status(status, &headers, &body))
    }

    async fn send_text(&self, request: reqwest::RequestBuilder) -> Result<String> {
        let response = request.send().await.map_err(classify_transport_error)?;
        let status = response.status();
        if status.is_success() {
            return response.text().await.map_err(GitHubError::Http);
        }
        let headers = response.headers().clone();
        let body = response.text().await.unwrap_or_default();
        Err(classify_status(status, &headers, &body))
    }
}

fn encode_repo_path(path: &str) -> String {
    path.split('/')
        .map(|seg| utf8_percent_encode(seg, TAG_SEGMENT).to_string())
        .collect::<Vec<_>>()
        .join("/")
}

fn classify_transport_error(error: reqwest::Error) -> GitHubError {
    if error.is_timeout() || error.is_connect() {
        GitHubError::Network { source: error }
    } else {
        GitHubError::Http(error)
    }
}

/// Map a non-success HTTP response to the typed error with the right hint.
/// Pure and header-driven so it is unit-testable without a live API.
fn classify_status(status: StatusCode, headers: &HeaderMap, body: &str) -> GitHubError {
    match status {
        StatusCode::UNAUTHORIZED => GitHubError::Unauthorized,
        StatusCode::TOO_MANY_REQUESTS => GitHubError::RateLimited,
        StatusCode::FORBIDDEN => {
            if is_rate_limited(headers) {
                GitHubError::RateLimited
            } else if let Some(scopes) = missing_scope(headers, body) {
                GitHubError::InsufficientScope { scopes }
            } else {
                GitHubError::Api {
                    status,
                    message: api_message(body),
                }
            }
        }
        StatusCode::NOT_FOUND => GitHubError::NotFound {
            resource: api_message(body),
        },
        _ => GitHubError::Api {
            status,
            message: api_message(body),
        },
    }
}

fn is_rate_limited(headers: &HeaderMap) -> bool {
    let remaining_zero = headers
        .get("x-ratelimit-remaining")
        .and_then(|v| v.to_str().ok())
        .map(|v| v.trim() == "0")
        .unwrap_or(false);
    remaining_zero || headers.contains_key("retry-after")
}

/// A 403 is only treated as a missing-scope failure when the response body
/// actually says so. GitHub sends `X-Accepted-OAuth-Scopes` on many responses,
/// including ones that are forbidden for unrelated reasons, so the header alone
/// is not evidence. The named scope still comes from that header. Precise
/// per-operation scope mapping is tracked in the scope-elevation follow-up.
fn missing_scope(headers: &HeaderMap, body: &str) -> Option<String> {
    if !body.to_lowercase().contains("scope") {
        return None;
    }
    accepted_scopes(headers)
}

/// The scopes GitHub says the endpoint accepts, taken from
/// `X-Accepted-OAuth-Scopes` so the hint names the real missing scope.
fn accepted_scopes(headers: &HeaderMap) -> Option<String> {
    headers
        .get("x-accepted-oauth-scopes")
        .and_then(|v| v.to_str().ok())
        .map(|v| v.trim().to_string())
        .filter(|v| !v.is_empty())
}

fn api_message(body: &str) -> String {
    if let Ok(parsed) = serde_json::from_str::<ApiErrorBody>(body) {
        if let Some(message) = parsed.message {
            return message;
        }
    }
    let trimmed = body.trim();
    if trimmed.is_empty() {
        "no response body".to_string()
    } else {
        trimmed.chars().take(200).collect()
    }
}

// ── PR & CI Check Actions via `gh` CLI ───────────────────────────────────────

/// One CI check item on a pull request.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct PrCheckItem {
    pub name: String,
    pub status: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub conclusion: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub run_id: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub url: Option<String>,
}

/// Pull request metadata + CI checks returned by `GET /api/sessions/{id}/git/pr-checks`.
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
pub struct PrChecksResponse {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub pr_number: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub pr_url: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub pr_title: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub state: Option<String>,
    pub checks: Vec<PrCheckItem>,
}

/// Failed GitHub Actions logs returned by `GET /api/sessions/{id}/git/failed-check-logs`.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct FailedCheckLogsResponse {
    pub logs: String,
    pub summary: String,
}

/// Result of `POST /api/sessions/{id}/git/pr/create`.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct PrCreateResult {
    pub url: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub number: Option<u64>,
}

/// Result of `POST /api/sessions/{id}/git/pr/merge`.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct PrMergeResult {
    pub ok: bool,
    pub output: String,
}

/// Extract the GitHub Actions workflow run id from a check's `detailsUrl`, e.g.
/// `https://github.com/org/repo/actions/runs/123456789/job/987654321` -> `Some(123456789)`.
pub fn extract_actions_run_id(url: &str) -> Option<u64> {
    let (_, after) = url.split_once("/actions/runs/")?;
    let digits: String = after.chars().take_while(|c| c.is_ascii_digit()).collect();
    if digits.is_empty() {
        None
    } else {
        digits.parse::<u64>().ok()
    }
}

/// Extract PR number from a GitHub pull request URL (`.../pull/42`).
pub fn extract_pr_number_from_url(url: &str) -> Option<u64> {
    let (_, after) = url.rsplit_once("/pull/")?;
    let digits: String = after.chars().take_while(|c| c.is_ascii_digit()).collect();
    if digits.is_empty() {
        None
    } else {
        digits.parse::<u64>().ok()
    }
}

/// Parse the JSON payload produced by `gh pr view --json number,url,title,state,statusCheckRollup`.
pub fn parse_pr_view_json(raw: &str) -> anyhow::Result<PrChecksResponse> {
    #[derive(Deserialize)]
    struct RawPrView {
        number: Option<u64>,
        url: Option<String>,
        title: Option<String>,
        state: Option<String>,
        #[serde(default, rename = "statusCheckRollup")]
        status_check_rollup: Vec<serde_json::Value>,
    }

    let parsed: RawPrView = serde_json::from_str(raw)?;
    let mut checks = Vec::with_capacity(parsed.status_check_rollup.len());

    for item in parsed.status_check_rollup {
        let typename = item
            .get("__typename")
            .and_then(|v| v.as_str())
            .unwrap_or_default();
        if typename == "StatusContext"
            || (item.get("context").is_some() && item.get("name").is_none())
        {
            let name = item
                .get("context")
                .and_then(|v| v.as_str())
                .unwrap_or("status")
                .to_string();
            let raw_state = item
                .get("state")
                .and_then(|v| v.as_str())
                .unwrap_or("PENDING")
                .to_ascii_lowercase();
            let (status, conclusion) = match raw_state.as_str() {
                "pending" | "expected" => ("pending".to_string(), None),
                other => ("completed".to_string(), Some(other.to_string())),
            };
            let url = item
                .get("targetUrl")
                .and_then(|v| v.as_str())
                .filter(|s| !s.is_empty())
                .map(str::to_string);
            let run_id = url.as_deref().and_then(extract_actions_run_id);
            checks.push(PrCheckItem {
                name,
                status,
                conclusion,
                run_id,
                url,
            });
        } else {
            let name = item
                .get("name")
                .and_then(|v| v.as_str())
                .unwrap_or("check")
                .to_string();
            let status = item
                .get("status")
                .and_then(|v| v.as_str())
                .unwrap_or("unknown")
                .to_ascii_lowercase();
            let conclusion = item
                .get("conclusion")
                .and_then(|v| v.as_str())
                .filter(|s| !s.is_empty())
                .map(|s| s.to_ascii_lowercase());
            let url = item
                .get("detailsUrl")
                .and_then(|v| v.as_str())
                .filter(|s| !s.is_empty())
                .map(str::to_string);
            let run_id = url.as_deref().and_then(extract_actions_run_id);
            checks.push(PrCheckItem {
                name,
                status,
                conclusion,
                run_id,
                url,
            });
        }
    }

    Ok(PrChecksResponse {
        pr_number: parsed.number,
        pr_url: parsed.url,
        pr_title: parsed.title,
        state: parsed.state,
        checks,
    })
}

fn run_gh(repo_path: &Path, args: &[&str]) -> anyhow::Result<std::process::Output> {
    Command::new("gh")
        .args(args)
        .current_dir(repo_path)
        .env("LC_ALL", "C")
        .output()
        .map_err(|e| {
            if e.kind() == std::io::ErrorKind::NotFound {
                anyhow::anyhow!(
                    "gh CLI not found in PATH; install GitHub CLI (https://cli.github.com)"
                )
            } else {
                anyhow::anyhow!("failed to run gh {}: {e}", args.join(" "))
            }
        })
}

/// Inspect the pull request and CI checks for the current branch in `repo_path`.
pub fn gh_pr_checks(repo_path: &Path) -> anyhow::Result<PrChecksResponse> {
    let output = run_gh(
        repo_path,
        &[
            "pr",
            "view",
            "--json",
            "number,url,title,state,statusCheckRollup",
        ],
    )?;
    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr);
        let lower = stderr.to_ascii_lowercase();
        if lower.contains("no pull requests found")
            || lower.contains("could not resolve to a pullrequest")
        {
            return Ok(PrChecksResponse::default());
        }
        anyhow::bail!("gh pr view failed: {}", stderr.trim());
    }
    let stdout = String::from_utf8_lossy(&output.stdout);
    parse_pr_view_json(&stdout)
}

fn is_failed_conclusion(conclusion: Option<&str>) -> bool {
    matches!(
        conclusion,
        Some("failure" | "timed_out" | "startup_failure" | "action_required" | "error")
    )
}

fn resolve_failed_run_id(repo_path: &Path) -> anyhow::Result<Option<u64>> {
    if let Ok(pr) = gh_pr_checks(repo_path) {
        if let Some(run_id) = pr
            .checks
            .iter()
            .find(|c| is_failed_conclusion(c.conclusion.as_deref()) && c.run_id.is_some())
            .and_then(|c| c.run_id)
        {
            return Ok(Some(run_id));
        }
    }

    // Fallback: ask `gh run list` for the latest failed run on the current branch.
    let branch_out = crate::git::command::run_git_quiet(repo_path, ["branch", "--show-current"])?;
    let branch = String::from_utf8_lossy(&branch_out.stdout)
        .trim()
        .to_string();
    if branch.is_empty() {
        return Ok(None);
    }

    let output = run_gh(
        repo_path,
        &[
            "run",
            "list",
            "--branch",
            &branch,
            "--status",
            "failure",
            "--limit",
            "1",
            "--json",
            "databaseId",
        ],
    )?;
    if !output.status.success() {
        return Ok(None);
    }
    #[derive(Deserialize)]
    struct RunEntry {
        #[serde(rename = "databaseId")]
        database_id: Option<u64>,
    }
    let runs: Vec<RunEntry> = serde_json::from_slice(&output.stdout).unwrap_or_default();
    Ok(runs.into_iter().find_map(|r| r.database_id))
}

/// Fetch failed step logs via `gh run view <run_id> --log-failed`.
pub fn gh_failed_check_logs(
    repo_path: &Path,
    run_id: Option<u64>,
) -> anyhow::Result<FailedCheckLogsResponse> {
    let target_run_id = match run_id {
        Some(id) => Some(id),
        None => resolve_failed_run_id(repo_path)?,
    };

    let Some(id) = target_run_id else {
        return Ok(FailedCheckLogsResponse {
            logs: String::new(),
            summary: "No failed GitHub Actions runs found for this branch".to_string(),
        });
    };

    let id_str = id.to_string();
    let output = run_gh(repo_path, &["run", "view", &id_str, "--log-failed"])?;
    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr).trim().to_string();
        anyhow::bail!("gh run view {id} --log-failed failed: {stderr}");
    }

    let raw_logs = String::from_utf8_lossy(&output.stdout).into_owned();
    let total_lines = raw_logs.lines().count();

    // Keep the tail bounded to 200 KiB so large CI logs never blow up JSON responses.
    const MAX_LOG_BYTES: usize = 200 * 1024;
    let logs = if raw_logs.len() > MAX_LOG_BYTES {
        let mut start = raw_logs.len() - MAX_LOG_BYTES;
        while start < raw_logs.len() && !raw_logs.is_char_boundary(start) {
            start += 1;
        }
        format!(
            "... [truncated to last {} KiB of {} lines] ...\n{}",
            MAX_LOG_BYTES / 1024,
            total_lines,
            &raw_logs[start..]
        )
    } else {
        raw_logs
    };

    let highlight = logs
        .lines()
        .find(|line| {
            let lower = line.to_ascii_lowercase();
            lower.contains("error") || lower.contains("failed") || lower.contains("panicked")
        })
        .map(|l| l.trim().chars().take(160).collect::<String>());

    let summary = match highlight {
        Some(h) if !h.is_empty() => format!("Run #{id} failed ({total_lines} lines): {h}"),
        _ => format!("Failed logs for run #{id} ({total_lines} lines)"),
    };

    Ok(FailedCheckLogsResponse { logs, summary })
}

/// Create a GitHub pull request for the current branch via `gh pr create`.
pub fn gh_pr_create(
    repo_path: &Path,
    title: &str,
    body: Option<&str>,
    base: Option<&str>,
    draft: bool,
) -> anyhow::Result<PrCreateResult> {
    let title = title.trim();
    if title.is_empty() {
        anyhow::bail!("PR title cannot be empty");
    }
    let body_text = body.unwrap_or("");
    let mut args: Vec<&str> = vec!["pr", "create", "--title", title, "--body", body_text];
    let base_trimmed = base.map(str::trim).filter(|s| !s.is_empty());
    if let Some(b) = base_trimmed {
        if b.starts_with('-') || b.chars().any(|c| c.is_whitespace() || c.is_control()) {
            anyhow::bail!("Invalid base branch name: {b:?}");
        }
        args.push("--base");
        args.push(b);
    }
    if draft {
        args.push("--draft");
    }

    let output = run_gh(repo_path, &args)?;
    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr).trim().to_string();
        let stdout = String::from_utf8_lossy(&output.stdout).trim().to_string();
        let detail = if !stderr.is_empty() { stderr } else { stdout };
        anyhow::bail!("gh pr create failed: {detail}");
    }

    let stdout = String::from_utf8_lossy(&output.stdout);
    let url = stdout
        .lines()
        .rev()
        .map(str::trim)
        .find(|l| l.starts_with("http://") || l.starts_with("https://"))
        .unwrap_or_else(|| stdout.trim())
        .to_string();
    let number = extract_pr_number_from_url(&url);

    Ok(PrCreateResult { url, number })
}

/// Merge the pull request for the current branch via `gh pr merge`.
pub fn gh_pr_merge(
    repo_path: &Path,
    method: Option<&str>,
    delete_branch: bool,
) -> anyhow::Result<PrMergeResult> {
    let mut args: Vec<&str> = vec!["pr", "merge"];
    match method.map(str::trim).filter(|s| !s.is_empty()) {
        None | Some("merge") => args.push("--merge"),
        Some("squash") => args.push("--squash"),
        Some("rebase") => args.push("--rebase"),
        Some(other) => {
            anyhow::bail!("Invalid merge method {other:?}; expected 'squash', 'merge', or 'rebase'")
        }
    }
    if delete_branch {
        args.push("--delete-branch");
    }

    let output = run_gh(repo_path, &args)?;
    let stdout = String::from_utf8_lossy(&output.stdout).trim().to_string();
    let stderr = String::from_utf8_lossy(&output.stderr).trim().to_string();
    let combined = match (stdout.is_empty(), stderr.is_empty()) {
        (true, true) => String::new(),
        (false, true) => stdout,
        (true, false) => stderr,
        (false, false) => format!("{stdout}\n{stderr}"),
    };

    if !output.status.success() {
        anyhow::bail!(
            "gh pr merge failed: {}",
            if combined.is_empty() {
                "unknown error"
            } else {
                &combined
            }
        );
    }

    Ok(PrMergeResult {
        ok: true,
        output: combined,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn config() -> GitHubClientConfig {
        GitHubClientConfig {
            api_base: "https://api.github.com".to_string(),
            user_agent: "agent-of-empires-test".to_string(),
            timeout: Duration::from_secs(5),
        }
    }

    #[test]
    fn unauthenticated_client_builds() {
        assert!(GitHubClient::unauthenticated(config()).is_ok());
    }

    #[test]
    fn api_base_trailing_slash_is_trimmed() {
        let mut cfg = config();
        cfg.api_base = "https://example.test/".to_string();
        let client = GitHubClient::unauthenticated(cfg).unwrap();
        assert_eq!(client.api_base, "https://example.test");
    }

    fn headers_with(pairs: &[(&'static str, &str)]) -> HeaderMap {
        let mut headers = HeaderMap::new();
        for (name, value) in pairs {
            headers.insert(
                HeaderName::from_static(name),
                HeaderValue::from_str(value).unwrap(),
            );
        }
        headers
    }

    #[test]
    fn unauthorized_maps_to_unauthorized() {
        let err = classify_status(StatusCode::UNAUTHORIZED, &HeaderMap::new(), "");
        assert!(matches!(err, GitHubError::Unauthorized));
    }

    #[test]
    fn forbidden_with_scope_error_names_the_scope() {
        let headers = headers_with(&[("x-accepted-oauth-scopes", "repo")]);
        let err = classify_status(
            StatusCode::FORBIDDEN,
            &headers,
            r#"{"message":"requires the repo scope"}"#,
        );
        match err {
            GitHubError::InsufficientScope { scopes } => assert_eq!(scopes, "repo"),
            other => panic!("expected InsufficientScope, got {other:?}"),
        }
    }

    #[test]
    fn forbidden_with_workflow_scope_names_workflow() {
        let headers = headers_with(&[("x-accepted-oauth-scopes", "repo, workflow")]);
        let err = classify_status(
            StatusCode::FORBIDDEN,
            &headers,
            r#"{"message":"missing the workflow scope"}"#,
        );
        match err {
            GitHubError::InsufficientScope { scopes } => assert!(scopes.contains("workflow")),
            other => panic!("expected InsufficientScope, got {other:?}"),
        }
    }

    #[test]
    fn forbidden_with_scope_header_but_no_scope_message_is_api() {
        // The header alone is not evidence; many 403s carry it.
        let headers = headers_with(&[("x-accepted-oauth-scopes", "repo")]);
        let err = classify_status(
            StatusCode::FORBIDDEN,
            &headers,
            r#"{"message":"Resource not accessible by integration"}"#,
        );
        assert!(matches!(err, GitHubError::Api { .. }));
    }

    #[test]
    fn forbidden_rate_limited_maps_to_rate_limited() {
        let headers = headers_with(&[("x-ratelimit-remaining", "0")]);
        let err = classify_status(StatusCode::FORBIDDEN, &headers, "");
        assert!(matches!(err, GitHubError::RateLimited));
    }

    #[test]
    fn too_many_requests_maps_to_rate_limited() {
        let err = classify_status(StatusCode::TOO_MANY_REQUESTS, &HeaderMap::new(), "");
        assert!(matches!(err, GitHubError::RateLimited));
    }

    #[test]
    fn plain_forbidden_maps_to_api_error() {
        let err = classify_status(
            StatusCode::FORBIDDEN,
            &HeaderMap::new(),
            r#"{"message":"Resource protected"}"#,
        );
        match err {
            GitHubError::Api { status, message } => {
                assert_eq!(status, StatusCode::FORBIDDEN);
                assert_eq!(message, "Resource protected");
            }
            other => panic!("expected Api, got {other:?}"),
        }
    }

    #[test]
    fn not_found_carries_message() {
        let err = classify_status(
            StatusCode::NOT_FOUND,
            &HeaderMap::new(),
            r#"{"message":"Not Found"}"#,
        );
        match err {
            GitHubError::NotFound { resource } => assert_eq!(resource, "Not Found"),
            other => panic!("expected NotFound, got {other:?}"),
        }
    }

    #[test]
    fn server_error_maps_to_api() {
        let err = classify_status(StatusCode::INTERNAL_SERVER_ERROR, &HeaderMap::new(), "");
        match err {
            GitHubError::Api { status, message } => {
                assert_eq!(status, StatusCode::INTERNAL_SERVER_ERROR);
                assert_eq!(message, "no response body");
            }
            other => panic!("expected Api, got {other:?}"),
        }
    }

    #[test]
    fn api_message_falls_back_to_raw_body() {
        assert_eq!(api_message("plain text error"), "plain text error");
    }

    #[test]
    fn tag_segment_encodes_slash_but_keeps_dots() {
        assert_eq!(
            utf8_percent_encode("release/1.2.3", TAG_SEGMENT).to_string(),
            "release%2F1.2.3"
        );
        assert_eq!(
            utf8_percent_encode("v1.2.3", TAG_SEGMENT).to_string(),
            "v1.2.3"
        );
    }

    #[test]
    fn encode_repo_path_preserves_slashes_and_encodes_segments() {
        assert_eq!(
            encode_repo_path("plugins/my plugin/aoe-plugin.toml"),
            "plugins/my%20plugin/aoe-plugin.toml"
        );
        assert_eq!(
            encode_repo_path("dir/file?x=1#frag.toml"),
            "dir/file%3Fx=1%23frag.toml"
        );
        assert_eq!(encode_repo_path("aoe-plugin.toml"), "aoe-plugin.toml");
    }

    #[test]
    fn parse_pr_view_json_handles_check_runs_and_status_contexts() {
        let raw = serde_json::json!({
            "number": 42,
            "url": "https://github.com/acme/gato/pull/42",
            "title": "Add checkpoints",
            "state": "OPEN",
            "statusCheckRollup": [
                {
                    "__typename": "CheckRun",
                    "name": "cargo test",
                    "status": "COMPLETED",
                    "conclusion": "FAILURE",
                    "detailsUrl": "https://github.com/acme/gato/actions/runs/987654321/job/111"
                },
                {
                    "__typename": "StatusContext",
                    "context": "ci/vercel",
                    "state": "SUCCESS",
                    "targetUrl": "https://vercel.com/deploy/1"
                }
            ]
        })
        .to_string();

        let parsed = parse_pr_view_json(&raw).unwrap();
        assert_eq!(parsed.pr_number, Some(42));
        assert_eq!(parsed.pr_title.as_deref(), Some("Add checkpoints"));
        assert_eq!(parsed.state.as_deref(), Some("OPEN"));
        assert_eq!(parsed.checks.len(), 2);
        assert_eq!(parsed.checks[0].name, "cargo test");
        assert_eq!(parsed.checks[0].status, "completed");
        assert_eq!(parsed.checks[0].conclusion.as_deref(), Some("failure"));
        assert_eq!(parsed.checks[0].run_id, Some(987654321));
        assert_eq!(parsed.checks[1].name, "ci/vercel");
        assert_eq!(parsed.checks[1].status, "completed");
        assert_eq!(parsed.checks[1].conclusion.as_deref(), Some("success"));
        assert_eq!(parsed.checks[1].run_id, None);
        assert_eq!(
            extract_pr_number_from_url("https://github.com/acme/gato/pull/42"),
            Some(42)
        );
    }
}
