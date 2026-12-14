//! Cross-platform workspace & OS utility operations (macOS + Linux):
//! - `open_external`: Finder/Files, Terminal, Cursor, VS Code, Zed, Browser
//! - `get_git_quick_status`: fast non-locking git stats + optional short-timeout `gh pr view`
//! - `detect_project_actions`: auto-detects runnable commands from package.json, Cargo.toml, Makefile, orca.yaml, .agent-of-empires/config.toml
//! - `send_native_notification`: argv-safe OS notifications with AI agent brand icons (macOS `UNUserNotificationCenter` / `alerter` / `terminal-notifier` / `osascript`; Linux `notify-send`)

use std::collections::{HashMap, HashSet};
use std::fs;
use std::io::{Read, Write};
use std::path::{Component, Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
use std::sync::{Mutex, OnceLock, RwLock};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use anyhow::{anyhow, bail, Context, Result};
use serde::{Deserialize, Serialize};

use crate::config_reader;
use crate::env_path;
use crate::models::{
    CreateCheckpointResponse, GitCommitResponse, GitConflictsResponse, GitCreatePrResponse,
    GitFailedCheckLogsResponse, GitMergePrResponse, GitPrChecksResponse, GitPushResponse,
    LazygitThemeInput, NotificationSoundsResponse, OkResponse, PrCheckItem,
    RestoreCheckpointResponse, SessionDirEntry, SessionDirResponse, SessionFileContentResponse,
    WorkspaceCheckpoint, WorkspaceCheckpointsResponse,
};
use crate::remote_machines::format_unix_secs_iso8601;
use crate::session_snapshots::DESKTOP_STATE_DIR;

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
pub struct GitPrSummary {
    pub number: u64,
    #[serde(default)]
    pub title: String,
    #[serde(default)]
    pub url: String,
    #[serde(default)]
    pub state: String,
    #[serde(default)]
    pub is_draft: bool,
    #[serde(default)]
    pub review_decision: Option<String>,
    /// Aggregated CI state: `"success"`, `"failure"`, `"pending"`, or `None`.
    #[serde(default)]
    pub checks_status: Option<String>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
pub struct GitQuickStatus {
    pub is_git_repo: bool,
    #[serde(default)]
    pub branch: Option<String>,
    #[serde(default)]
    pub base_branch: Option<String>,
    #[serde(default)]
    pub dirty_count: usize,
    #[serde(default)]
    pub insertions: usize,
    #[serde(default)]
    pub deletions: usize,
    #[serde(default)]
    pub ahead: usize,
    #[serde(default)]
    pub behind: usize,
    #[serde(default)]
    pub merged_into_base: bool,
    #[serde(default)]
    pub pr: Option<GitPrSummary>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct ProjectAction {
    pub id: String,
    pub label: String,
    pub command: String,
    /// Origin file (e.g. `"package.json"`, `"Cargo.toml"`, `"Makefile"`, `"orca.yaml"`, `"gato"`).
    pub source: String,
}

// ============================================================================
// 1. Open External (Finder / Terminal / Editors / Browser)
// ============================================================================

fn expand_local_path_with_home(trimmed: &str, home: Option<&Path>) -> Result<String> {
    if trimmed == "~" {
        let h = home.ok_or_else(|| anyhow::anyhow!("Cannot expand home directory"))?;
        return Ok(h.to_string_lossy().into_owned());
    }
    if let Some(rest) = trimmed.strip_prefix("~/") {
        let h = home.ok_or_else(|| anyhow::anyhow!("Cannot expand home directory"))?;
        return Ok(h.join(rest).to_string_lossy().into_owned());
    }
    if trimmed.starts_with('~') {
        bail!("Unsupported tilde path syntax: {trimmed}");
    }
    Ok(trimmed.to_string())
}

fn validate_external_arg_with_home(raw: &str, is_url: bool, home: Option<&Path>) -> Result<String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        bail!("Target path or URL cannot be empty");
    }
    if trimmed.chars().any(|c| c.is_control()) {
        bail!("Target contains control characters");
    }
    if is_url {
        if !(trimmed.starts_with("http://") || trimmed.starts_with("https://")) {
            bail!("Browser target must start with http:// or https://");
        }
        Ok(trimmed.to_string())
    } else {
        if trimmed.starts_with('-') {
            bail!("Path cannot start with '-'");
        }
        let expanded = expand_local_path_with_home(trimmed, home)?;
        if expanded.starts_with('-') {
            bail!("Path cannot start with '-'");
        }
        if !Path::new(&expanded).exists() {
            bail!("Path does not exist locally: {trimmed}");
        }
        Ok(expanded)
    }
}

fn validate_external_arg(raw: &str, is_url: bool) -> Result<String> {
    let home = dirs::home_dir();
    validate_external_arg_with_home(raw, is_url, home.as_deref())
}

fn spawn_detached(cmd: &mut Command) -> Result<()> {
    let mut child = cmd
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .context("failed to launch external application")?;
    // Reap asynchronously so launched OS helpers never leave zombie processes.
    std::thread::spawn(move || {
        let _ = child.wait();
    });
    Ok(())
}

fn binary_in_path(name: &str) -> bool {
    env_path::resolve_binary(name).is_some()
}

fn resolve_gh_binary() -> Option<std::path::PathBuf> {
    static GH_BIN: RwLock<Option<Option<std::path::PathBuf>>> = RwLock::new(None);
    if let Ok(guard) = GH_BIN.read() {
        if let Some(ref cached) = *guard {
            if cached.is_some() || env_path::is_login_shell_probe_complete() {
                return cached.clone();
            }
        }
    }
    let resolved = env_path::resolve_binary("gh");
    if resolved.is_some() || env_path::is_login_shell_probe_complete() {
        if let Ok(mut guard) = GH_BIN.write() {
            *guard = Some(resolved.clone());
        }
    }
    resolved
}

fn resolve_git_binary() -> std::path::PathBuf {
    static GIT_BIN: OnceLock<std::path::PathBuf> = OnceLock::new();
    GIT_BIN
        .get_or_init(|| {
            env_path::resolve_binary("git").unwrap_or_else(|| std::path::PathBuf::from("git"))
        })
        .clone()
}

fn build_default_or_finder_command_args(
    arg: &str,
    normalized: &str,
    is_file: bool,
) -> Option<(&'static str, Vec<String>)> {
    #[cfg(target_os = "macos")]
    {
        match normalized {
            "default" | "browser" => Some(("open", vec!["--".to_string(), arg.to_string()])),
            "finder" => {
                if is_file {
                    Some(("open", vec!["-R".to_string(), arg.to_string()]))
                } else {
                    Some(("open", vec!["--".to_string(), arg.to_string()]))
                }
            }
            _ => None,
        }
    }

    #[cfg(target_os = "linux")]
    {
        match normalized {
            "default" | "browser" => Some(("xdg-open", vec![arg.to_string()])),
            "finder" => {
                let target_dir = if is_file {
                    Path::new(arg)
                        .parent()
                        .map(|p| p.to_string_lossy().into_owned())
                        .unwrap_or_else(|| arg.to_string())
                } else {
                    arg.to_string()
                };
                Some(("xdg-open", vec![target_dir]))
            }
            _ => None,
        }
    }

    #[cfg(target_os = "windows")]
    {
        let _ = is_file;
        match normalized {
            "default" | "browser" => Some((
                "cmd",
                vec![
                    "/C".to_string(),
                    "start".to_string(),
                    String::new(),
                    arg.to_string(),
                ],
            )),
            "finder" => Some(("explorer", vec![arg.to_string()])),
            _ => None,
        }
    }

    #[cfg(not(any(target_os = "macos", target_os = "linux", target_os = "windows")))]
    {
        let _ = (arg, normalized, is_file);
        None
    }
}

pub fn open_external(path_or_url: &str, target: &str) -> Result<()> {
    let normalized = target.trim().to_ascii_lowercase();
    let is_browser = normalized == "browser";
    let arg = validate_external_arg(path_or_url, is_browser)?;

    if matches!(normalized.as_str(), "default" | "browser" | "finder") {
        let is_file = !is_browser && Path::new(&arg).is_file();
        if let Some((program, args)) =
            build_default_or_finder_command_args(&arg, normalized.as_str(), is_file)
        {
            return spawn_detached(Command::new(program).args(args));
        }
        bail!("open_external is supported on macOS, Linux, and Windows");
    }

    #[cfg(target_os = "macos")]
    {
        match normalized.as_str() {
            "terminal" => {
                let dir = if Path::new(&arg).is_file() {
                    Path::new(&arg)
                        .parent()
                        .map(|p| p.to_string_lossy().into_owned())
                        .unwrap_or_else(|| arg.clone())
                } else {
                    arg
                };
                if Path::new("/Applications/Ghostty.app").exists() {
                    spawn_detached(Command::new("open").args(["-a", "Ghostty", "--", &dir]))
                } else {
                    spawn_detached(Command::new("open").args(["-a", "Terminal", "--", &dir]))
                }
            }
            "cursor" => {
                if let Some(bin) = env_path::resolve_binary("cursor") {
                    spawn_detached(Command::new(bin).args(["--", &arg]))
                } else {
                    spawn_detached(Command::new("open").args(["-a", "Cursor", "--", &arg]))
                }
            }
            "vscode" => {
                if let Some(bin) = env_path::resolve_binary("code") {
                    spawn_detached(Command::new(bin).args(["--", &arg]))
                } else {
                    spawn_detached(Command::new("open").args([
                        "-a",
                        "Visual Studio Code",
                        "--",
                        &arg,
                    ]))
                }
            }
            "zed" => {
                if let Some(bin) = env_path::resolve_binary("zed") {
                    spawn_detached(Command::new(bin).args(["--", &arg]))
                } else {
                    spawn_detached(Command::new("open").args(["-a", "Zed", "--", &arg]))
                }
            }
            other => bail!("Unsupported external target: '{other}'"),
        }
    }

    #[cfg(target_os = "linux")]
    {
        match normalized.as_str() {
            "terminal" => {
                let dir = if Path::new(&arg).is_file() {
                    Path::new(&arg)
                        .parent()
                        .map(|p| p.to_string_lossy().into_owned())
                        .unwrap_or_else(|| arg.clone())
                } else {
                    arg
                };
                if let Some(bin) = env_path::resolve_binary("ghostty") {
                    spawn_detached(Command::new(bin).arg(format!("--working-directory={dir}")))
                } else if let Some(bin) = env_path::resolve_binary("kitty") {
                    spawn_detached(Command::new(bin).args(["--directory", &dir]))
                } else if let Some(bin) = env_path::resolve_binary("alacritty") {
                    spawn_detached(Command::new(bin).args(["--working-directory", &dir]))
                } else if let Some(bin) = env_path::resolve_binary("gnome-terminal") {
                    spawn_detached(Command::new(bin).arg(format!("--working-directory={dir}")))
                } else if let Some(bin) = env_path::resolve_binary("konsole") {
                    spawn_detached(Command::new(bin).args(["--workdir", &dir]))
                } else {
                    spawn_detached(Command::new("x-terminal-emulator").current_dir(&dir))
                }
            }
            "cursor" => {
                let bin = env_path::resolve_binary("cursor")
                    .unwrap_or_else(|| std::path::PathBuf::from("cursor"));
                spawn_detached(Command::new(bin).args(["--", &arg]))
            }
            "vscode" => {
                let bin = env_path::resolve_binary("code")
                    .unwrap_or_else(|| std::path::PathBuf::from("code"));
                spawn_detached(Command::new(bin).args(["--", &arg]))
            }
            "zed" => {
                let bin = env_path::resolve_binary("zed")
                    .unwrap_or_else(|| std::path::PathBuf::from("zed"));
                spawn_detached(Command::new(bin).args(["--", &arg]))
            }
            other => bail!("Unsupported external target: '{other}'"),
        }
    }

    #[cfg(not(any(target_os = "macos", target_os = "linux")))]
    {
        let _ = arg;
        bail!("Unsupported external target: '{normalized}'")
    }
}

// ============================================================================
// 2. Fast Git Quick Status + Optional Short-Timeout PR Info (with TTL caches)
// ============================================================================

const GIT_CMD_TIMEOUT: Duration = Duration::from_millis(2000);
const GIT_STATUS_CACHE_TTL: Duration = Duration::from_secs(8);
const DEFAULT_BASE_CACHE_TTL: Duration = Duration::from_secs(60);
const GH_PR_CACHE_TTL: Duration = Duration::from_secs(60);
const PROJECT_ACTIONS_CACHE_TTL: Duration = Duration::from_secs(30);
const MAX_CACHE_ENTRIES: usize = 256;
const MAX_CMD_STDOUT_BYTES: u64 = 2 * 1024 * 1024;
const MAX_ACTION_FILE_BYTES: u64 = 512 * 1024;

type TtlCache<K, V> = OnceLock<Mutex<HashMap<K, (Instant, V)>>>;

/// Validate a git ref / branch name before passing it to `git` subcommands.
/// Rejects empty strings, leading `-` (option injection), whitespace, and control chars.
fn validate_git_ref_arg(raw: &str) -> Option<&str> {
    let trimmed = raw.trim();
    if trimmed.is_empty()
        || trimmed.starts_with('-')
        || trimmed.chars().any(|c| c.is_whitespace() || c.is_control())
    {
        return None;
    }
    Some(trimmed)
}

/// Spawn a subprocess, drain up to `MAX_CMD_STDOUT_BYTES` of `stdout`
/// concurrently on a background thread so large outputs (> 64 KiB OS pipe
/// buffer) NEVER deadlock `try_wait()`, and kill + reap the direct child if
/// `timeout` expires (without blocking on `reader.join()` in case a grandchild
/// still holds the pipe open).
fn run_command_stdout_with_timeout(cmd: &mut Command, timeout: Duration) -> Option<Vec<u8>> {
    let mut child = cmd
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .ok()?;

    let stdout = child.stdout.take()?;
    let reader = std::thread::spawn(move || {
        let mut buf = Vec::new();
        let _ = stdout.take(MAX_CMD_STDOUT_BYTES).read_to_end(&mut buf);
        buf
    });

    let deadline = Instant::now() + timeout;
    let success = loop {
        match child.try_wait() {
            Ok(Some(status)) => break status.success(),
            Ok(None) => {
                if Instant::now() >= deadline {
                    let _ = child.kill();
                    let _ = child.wait();
                    // Detach reader thread on timeout so a grandchild holding
                    // stdout open can never hang this blocking worker forever.
                    drop(reader);
                    return None;
                }
                std::thread::sleep(Duration::from_millis(12));
            }
            Err(_) => {
                let _ = child.kill();
                let _ = child.wait();
                drop(reader);
                return None;
            }
        }
    };

    let bytes = reader.join().ok()?;
    if success {
        Some(bytes)
    } else {
        None
    }
}

fn run_git(repo: &Path, args: &[&str]) -> Option<String> {
    let mut cmd = Command::new(resolve_git_binary());
    cmd.env("PATH", env_path::enriched_path_os())
        .arg("--no-optional-locks")
        .arg("-C")
        .arg(repo)
        .args(args);
    let bytes = run_command_stdout_with_timeout(&mut cmd, GIT_CMD_TIMEOUT)?;
    Some(String::from_utf8_lossy(&bytes).into_owned())
}

fn prune_expired<K: Eq + std::hash::Hash, V>(map: &mut HashMap<K, (Instant, V)>, ttl: Duration) {
    if map.len() > MAX_CACHE_ENTRIES {
        map.retain(|_, (ts, _)| ts.elapsed() < ttl);
        if map.len() > MAX_CACHE_ENTRIES {
            map.clear();
        }
    }
}

fn detect_default_base(repo: &Path) -> Option<String> {
    static BASE_CACHE: TtlCache<String, Option<String>> = OnceLock::new();
    let cache = BASE_CACHE.get_or_init(|| Mutex::new(HashMap::new()));
    let key = repo.to_string_lossy().into_owned();
    if let Ok(guard) = cache.lock() {
        if let Some((ts, cached)) = guard.get(&key) {
            if ts.elapsed() < DEFAULT_BASE_CACHE_TTL {
                return cached.clone();
            }
        }
    }

    let resolved = if let Some(sym) = run_git(
        repo,
        &["symbolic-ref", "--short", "refs/remotes/origin/HEAD"],
    ) {
        let trimmed = sym.trim();
        trimmed
            .strip_prefix("origin/")
            .filter(|b| !b.is_empty())
            .map(str::to_string)
    } else {
        None
    }
    .or_else(|| {
        ["main", "master"].into_iter().find_map(|candidate| {
            run_git(repo, &["rev-parse", "--verify", "--quiet", candidate])
                .map(|_| candidate.to_string())
        })
    });

    if let Ok(mut guard) = cache.lock() {
        prune_expired(&mut guard, DEFAULT_BASE_CACHE_TTL);
        guard.insert(key, (Instant::now(), resolved.clone()));
    }
    resolved
}

/// Parse `git status --porcelain=v2 --branch` output into `(branch, dirty_count)`.
fn parse_porcelain_v2_status(output: &str) -> (Option<String>, usize) {
    let mut branch: Option<String> = None;
    let mut dirty = 0usize;
    for line in output.lines() {
        if let Some(rest) = line.strip_prefix("# branch.head ") {
            let trimmed = rest.trim();
            if !trimmed.is_empty() {
                branch = Some(if trimmed == "(detached)" {
                    "HEAD".to_string()
                } else {
                    trimmed.to_string()
                });
            }
        } else if !line.starts_with('#') && !line.trim().is_empty() {
            dirty += 1;
        }
    }
    (branch, dirty)
}

fn parse_numstat(output: &str) -> (usize, usize) {
    let mut ins = 0usize;
    let mut del = 0usize;
    for line in output.lines() {
        let mut parts = line.split('\t');
        let a = parts
            .next()
            .and_then(|s| s.parse::<usize>().ok())
            .unwrap_or(0);
        let d = parts
            .next()
            .and_then(|s| s.parse::<usize>().ok())
            .unwrap_or(0);
        ins += a;
        del += d;
    }
    (ins, del)
}

fn fetch_gh_pr_with_timeout(repo: &Path, timeout: Duration) -> Option<GitPrSummary> {
    let gh_bin = resolve_gh_binary()?;
    let mut cmd = Command::new(&gh_bin);
    cmd.env("PATH", env_path::enriched_path_os())
        .current_dir(repo)
        .args([
            "pr",
            "view",
            "--json",
            "number,title,url,state,isDraft,reviewDecision,statusCheckRollup",
        ]);
    let stdout = run_command_stdout_with_timeout(&mut cmd, timeout)?;
    let v: serde_json::Value = serde_json::from_slice(&stdout).ok()?;
    let number = v.get("number")?.as_u64()?;
    let title = v
        .get("title")
        .and_then(|x| x.as_str())
        .unwrap_or_default()
        .to_string();
    let url = v
        .get("url")
        .and_then(|x| x.as_str())
        .unwrap_or_default()
        .to_string();
    let state = v
        .get("state")
        .and_then(|x| x.as_str())
        .unwrap_or_default()
        .to_string();
    let is_draft = v.get("isDraft").and_then(|x| x.as_bool()).unwrap_or(false);
    let review_decision = v
        .get("reviewDecision")
        .and_then(|x| x.as_str())
        .filter(|s| !s.is_empty())
        .map(str::to_string);
    let checks_status = summarize_status_checks(v.get("statusCheckRollup"));
    Some(GitPrSummary {
        number,
        title,
        url,
        state,
        is_draft,
        review_decision,
        checks_status,
    })
}

fn fetch_gh_pr_cached(repo: &Path, branch: &str) -> Option<GitPrSummary> {
    static PR_CACHE: TtlCache<(String, String), Option<GitPrSummary>> = OnceLock::new();
    let cache = PR_CACHE.get_or_init(|| Mutex::new(HashMap::new()));
    let key = (repo.to_string_lossy().into_owned(), branch.to_string());
    if let Ok(guard) = cache.lock() {
        if let Some((ts, cached)) = guard.get(&key) {
            if ts.elapsed() < GH_PR_CACHE_TTL {
                return cached.clone();
            }
        }
    }

    let pr = fetch_gh_pr_with_timeout(repo, Duration::from_millis(1600));
    if let Ok(mut guard) = cache.lock() {
        prune_expired(&mut guard, GH_PR_CACHE_TTL);
        guard.insert(key, (Instant::now(), pr.clone()));
    }
    pr
}

fn summarize_status_checks(rollup: Option<&serde_json::Value>) -> Option<String> {
    let arr = rollup?.as_array()?;
    if arr.is_empty() {
        return None;
    }
    let mut any_pending = false;
    for item in arr {
        let conclusion = item
            .get("conclusion")
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .to_ascii_uppercase();
        let state = item
            .get("state")
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .to_ascii_uppercase();
        let status = item
            .get("status")
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .to_ascii_uppercase();

        if matches!(
            conclusion.as_str(),
            "FAILURE" | "TIMED_OUT" | "CANCELLED" | "ACTION_REQUIRED" | "STARTUP_FAILURE"
        ) || matches!(state.as_str(), "FAILURE" | "ERROR")
        {
            return Some("failure".to_string());
        }
        if matches!(
            status.as_str(),
            "IN_PROGRESS" | "QUEUED" | "PENDING" | "WAITING"
        ) || state == "PENDING"
            || (conclusion.is_empty() && state.is_empty())
        {
            any_pending = true;
        }
    }
    if any_pending {
        Some("pending".to_string())
    } else {
        Some("success".to_string())
    }
}

pub fn get_git_quick_status(
    project_path: &str,
    base_branch_hint: Option<&str>,
    include_pr: bool,
) -> GitQuickStatus {
    static GIT_CACHE: TtlCache<(String, Option<String>), GitQuickStatus> = OnceLock::new();

    let trimmed_path = project_path.trim();
    let repo = Path::new(trimmed_path);
    if trimmed_path.is_empty() || !repo.exists() {
        return GitQuickStatus::default();
    }

    let normalized_hint = base_branch_hint
        .and_then(validate_git_ref_arg)
        .map(str::to_string);
    let cache = GIT_CACHE.get_or_init(|| Mutex::new(HashMap::new()));
    let cache_key = (trimmed_path.to_string(), normalized_hint.clone());

    let mut status = if let Ok(guard) = cache.lock() {
        guard
            .get(&cache_key)
            .filter(|(ts, _)| ts.elapsed() < GIT_STATUS_CACHE_TTL)
            .map(|(_, st)| st.clone())
    } else {
        None
    }
    .unwrap_or_else(|| {
        // Single `git status --porcelain=v2 --branch` returns BOTH branch + dirty count.
        let Some(status_raw) = run_git(repo, &["status", "--porcelain=v2", "--branch"]) else {
            return GitQuickStatus::default();
        };
        let (parsed_branch, dirty_count) = parse_porcelain_v2_status(&status_raw);
        let branch = parsed_branch.unwrap_or_else(|| "HEAD".to_string());

        let (insertions, deletions) = if dirty_count > 0 {
            run_git(repo, &["diff", "--numstat", "HEAD"])
                .map(|s| parse_numstat(&s))
                .unwrap_or((0, 0))
        } else {
            (0, 0)
        };

        let base_branch = normalized_hint
            .clone()
            .or_else(|| detect_default_base(repo))
            .and_then(|b| validate_git_ref_arg(&b).map(str::to_string));

        let (mut ahead, mut behind, mut merged_into_base) = (0usize, 0usize, false);
        if let Some(ref base) = base_branch {
            let range = format!("{base}...HEAD");
            if let Some(counts) = run_git(
                repo,
                &[
                    "rev-list",
                    "--left-right",
                    "--count",
                    "--end-of-options",
                    &range,
                ],
            ) {
                let mut nums = counts.split_whitespace();
                behind = nums.next().and_then(|s| s.parse().ok()).unwrap_or(0);
                ahead = nums.next().and_then(|s| s.parse().ok()).unwrap_or(0);
            }
            if branch != *base && dirty_count == 0 {
                merged_into_base = run_git(
                    repo,
                    &[
                        "merge-base",
                        "--is-ancestor",
                        "--end-of-options",
                        "HEAD",
                        base,
                    ],
                )
                .is_some();
            }
        }

        let fresh = GitQuickStatus {
            is_git_repo: true,
            branch: Some(branch),
            base_branch,
            dirty_count,
            insertions,
            deletions,
            ahead,
            behind,
            merged_into_base,
            pr: None,
        };

        if let Ok(mut guard) = cache.lock() {
            prune_expired(&mut guard, GIT_STATUS_CACHE_TTL);
            guard.insert(cache_key.clone(), (Instant::now(), fresh.clone()));
        }
        fresh
    });

    if include_pr && status.is_git_repo {
        let branch_name = status.branch.as_deref().unwrap_or("HEAD");
        status.pr = fetch_gh_pr_cached(repo, branch_name);
    }

    status
}

// ============================================================================
// 3. Auto-Detect Runnable Project Actions
// ============================================================================

fn detect_node_pm(repo: &Path) -> &'static str {
    if repo.join("pnpm-lock.yaml").exists() {
        "pnpm"
    } else if repo.join("bun.lockb").exists() || repo.join("bun.lock").exists() {
        "bun"
    } else if repo.join("yarn.lock").exists() {
        "yarn"
    } else {
        "npm"
    }
}

pub fn detect_project_actions(project_path: &str) -> Vec<ProjectAction> {
    static ACTIONS_CACHE: TtlCache<String, Vec<ProjectAction>> = OnceLock::new();

    let trimmed = project_path.trim();
    let repo = Path::new(trimmed);
    if trimmed.is_empty() || !repo.is_dir() {
        return Vec::new();
    }

    let cache = ACTIONS_CACHE.get_or_init(|| Mutex::new(HashMap::new()));
    if let Ok(guard) = cache.lock() {
        if let Some((ts, cached)) = guard.get(trimmed) {
            if ts.elapsed() < PROJECT_ACTIONS_CACHE_TTL {
                return cached.clone();
            }
        }
    }

    let actions = detect_project_actions_uncached(repo);
    if let Ok(mut guard) = cache.lock() {
        prune_expired(&mut guard, PROJECT_ACTIONS_CACHE_TTL);
        guard.insert(trimmed.to_string(), (Instant::now(), actions.clone()));
    }
    actions
}

fn read_bounded_utf8(path: &Path, max_bytes: u64) -> Option<String> {
    let file = fs::File::open(path).ok()?;
    let mut buf = Vec::new();
    file.take(max_bytes + 1).read_to_end(&mut buf).ok()?;
    if buf.len() as u64 > max_bytes {
        return None;
    }
    String::from_utf8(buf).ok()
}

fn detect_project_actions_uncached(repo: &Path) -> Vec<ProjectAction> {
    let mut actions = Vec::new();
    let mut seen_cmds: HashSet<String> = HashSet::new();
    let mut push_unique = |id: String, label: String, command: String, source: &str| {
        if seen_cmds.insert(command.clone()) {
            actions.push(ProjectAction {
                id,
                label,
                command,
                source: source.to_string(),
            });
        }
    };

    // 1. package.json scripts
    if let Some(raw) = read_bounded_utf8(&repo.join("package.json"), MAX_ACTION_FILE_BYTES) {
        if let Ok(val) = serde_json::from_str::<serde_json::Value>(&raw) {
            if let Some(scripts) = val.get("scripts").and_then(|s| s.as_object()) {
                let pm = detect_node_pm(repo);
                let priority = [
                    "dev",
                    "start",
                    "test",
                    "build",
                    "lint",
                    "typecheck",
                    "check",
                ];
                let mut names: Vec<&String> = Vec::new();
                for p in priority {
                    if let Some((k, _)) = scripts.iter().find(|(k, _)| k.as_str() == p) {
                        names.push(k);
                    }
                }
                let mut rest: Vec<&String> = scripts
                    .keys()
                    .filter(|k| !priority.contains(&k.as_str()))
                    .collect();
                rest.sort();
                names.extend(rest);

                for name in names.into_iter().take(12) {
                    let cmd = if pm == "npm" && name != "test" && name != "start" {
                        format!("npm run {name}")
                    } else {
                        format!("{pm} {name}")
                    };
                    push_unique(format!("pkg:{name}"), name.to_string(), cmd, "package.json");
                }
            }
        }
    }

    // 2. Cargo.toml
    if repo.join("Cargo.toml").is_file() {
        for (id, label, cmd) in [
            ("cargo:check", "cargo check", "cargo check"),
            ("cargo:test", "cargo test", "cargo test"),
            ("cargo:build", "cargo build", "cargo build"),
            ("cargo:run", "cargo run", "cargo run"),
        ] {
            push_unique(id.into(), label.into(), cmd.into(), "Cargo.toml");
        }
    }

    // 3. Makefile targets
    if let Some(mk) = read_bounded_utf8(&repo.join("Makefile"), MAX_ACTION_FILE_BYTES) {
        let mut count = 0usize;
        for line in mk.lines() {
            if line.starts_with('\t') || line.starts_with(' ') || line.starts_with('#') {
                continue;
            }
            let Some((lhs, rhs)) = line.split_once(':') else {
                continue;
            };
            // Skip variable assignments (`FOO := bar`) and special dot-targets.
            if rhs.starts_with('=') || lhs.contains('=') || lhs.contains('$') {
                continue;
            }
            let target = lhs.trim();
            if target.is_empty()
                || target.starts_with('.')
                || target.starts_with('_')
                || target.contains(' ')
                || target.contains('/')
                || target.contains('%')
            {
                continue;
            }
            push_unique(
                format!("make:{target}"),
                format!("make {target}"),
                format!("make {target}"),
                "Makefile",
            );
            count += 1;
            if count >= 10 {
                break;
            }
        }
    }

    // 4. orca.yaml / orca.yml (`scripts:` or `actions:` simple key: command lines)
    for fname in ["orca.yaml", "orca.yml"] {
        if let Some(yaml) = read_bounded_utf8(&repo.join(fname), MAX_ACTION_FILE_BYTES) {
            let mut in_section = false;
            for raw in yaml.lines() {
                let trimmed = raw.trim();
                if trimmed.is_empty() || trimmed.starts_with('#') {
                    continue;
                }
                if !raw.starts_with(' ') && !raw.starts_with('\t') {
                    in_section = matches!(trimmed, "scripts:" | "actions:" | "commands:");
                    continue;
                }
                if in_section {
                    if let Some((k, v)) = trimmed.split_once(':') {
                        let key = k.trim().trim_matches(['"', '\'']);
                        let val = v.trim().trim_matches(['"', '\'']);
                        if !key.is_empty() && !val.is_empty() {
                            push_unique(
                                format!("orca:{key}"),
                                key.to_string(),
                                val.to_string(),
                                fname,
                            );
                        }
                    }
                }
            }
        }
    }

    // 5. Repo-local Gato / AoE hooks (`.agent-of-empires/config.toml` or `.gato/config.toml`)
    for rel in [".gato/config.toml", ".agent-of-empires/config.toml"] {
        if let Some(raw) = read_bounded_utf8(&repo.join(rel), MAX_ACTION_FILE_BYTES) {
            if let Ok(doc) = toml::from_str::<toml::Value>(&raw) {
                if let Some(hooks) = doc.get("hooks").and_then(|h| h.as_table()) {
                    for (k, v) in hooks {
                        if let Some(arr) = v.as_array() {
                            for (idx, item) in arr.iter().enumerate() {
                                if let Some(cmd) =
                                    item.as_str().map(str::trim).filter(|s| !s.is_empty())
                                {
                                    push_unique(
                                        format!("gato:{k}:{idx}"),
                                        format!("hook: {k}"),
                                        cmd.to_string(),
                                        rel,
                                    );
                                }
                            }
                        } else if let Some(cmd) =
                            v.as_str().map(str::trim).filter(|s| !s.is_empty())
                        {
                            push_unique(
                                format!("gato:{k}"),
                                format!("hook: {k}"),
                                cmd.to_string(),
                                rel,
                            );
                        }
                    }
                }
            }
        }
    }

    actions
}

// ============================================================================
// 4. Argv-Safe Native OS Notifications (with AI Agent Brand Icons)
// ============================================================================

#[cfg_attr(not(any(target_os = "macos", test)), allow(dead_code))]
fn sanitize_notification_subtitle(tool: Option<&str>) -> Option<String> {
    let trimmed = tool.map(str::trim).filter(|t| !t.is_empty())?;
    let cleaned: String = crate::notif_icons::tool_display_name(trimmed)
        .chars()
        .filter(|c| !c.is_control() || *c == ' ')
        .take(80)
        .collect();
    if cleaned.trim().is_empty() {
        None
    } else {
        Some(cleaned)
    }
}

/// Guard against `NSUserDefaults` treating a leading `-` value as a CLI option
/// in `alerter` / `terminal-notifier`.
#[cfg_attr(not(any(target_os = "macos", test)), allow(dead_code))]
fn guard_leading_dash(value: &str) -> String {
    if value.starts_with('-') {
        format!(" {value}")
    } else {
        value.to_string()
    }
}

#[cfg_attr(not(any(target_os = "linux", test)), allow(dead_code))]
fn build_notify_send_args(
    title: &str,
    body: &str,
    icon_path: Option<&Path>,
) -> Vec<std::ffi::OsString> {
    let mut args: Vec<std::ffi::OsString> = Vec::with_capacity(6);
    args.push("--app-name=Gato".into());
    if let Some(path) = icon_path {
        args.push("-i".into());
        args.push(path.as_os_str().to_os_string());
    }
    args.push("--".into());
    args.push(title.into());
    args.push(body.into());
    args
}

#[cfg_attr(not(any(target_os = "macos", test)), allow(dead_code))]
fn build_macos_helper_args(
    helper: &str,
    title: &str,
    subtitle: Option<&str>,
    body: &str,
    icon_path: Option<&Path>,
) -> Vec<std::ffi::OsString> {
    // Both `alerter` and `terminal-notifier` require a non-empty `-message`.
    let (resolved_title, resolved_body) = if body.trim().is_empty() {
        ("Gato", title)
    } else if title.trim().is_empty() {
        ("Gato", body)
    } else {
        (title, body)
    };

    let mut args: Vec<std::ffi::OsString> = Vec::with_capacity(10);
    args.push("-title".into());
    args.push(guard_leading_dash(resolved_title).into());
    if let Some(sub) = subtitle.filter(|s| !s.trim().is_empty()) {
        args.push("-subtitle".into());
        args.push(guard_leading_dash(sub).into());
    }
    args.push("-message".into());
    args.push(guard_leading_dash(resolved_body).into());
    if let Some(path) = icon_path {
        args.push("-contentImage".into());
        args.push(path.as_os_str().to_os_string());
    }
    if helper == "alerter" {
        // Ensure detached `alerter` exits cleanly if the user never clicks it.
        args.push("-timeout".into());
        args.push("10".into());
    }
    args
}

#[cfg_attr(not(any(target_os = "macos", test)), allow(dead_code))]
fn build_osascript_notification_args(
    title: &str,
    subtitle: Option<&str>,
    body: &str,
) -> Vec<String> {
    if let Some(sub) = subtitle.filter(|s| !s.trim().is_empty()) {
        vec![
            "-e".into(),
            "on run argv".into(),
            "-e".into(),
            "display notification (item 2 of argv) with title (item 1 of argv) subtitle (item 3 of argv)".into(),
            "-e".into(),
            "end run".into(),
            "--".into(),
            title.into(),
            body.into(),
            sub.into(),
        ]
    } else {
        vec![
            "-e".into(),
            "on run argv".into(),
            "-e".into(),
            "display notification (item 2 of argv) with title (item 1 of argv)".into(),
            "-e".into(),
            "end run".into(),
            "--".into(),
            title.into(),
            body.into(),
        ]
    }
}

/// Returns `true` ONLY when running inside a real macOS `.app` bundle with a
/// non-empty `CFBundleIdentifier` and a `bundleURL` ending in `.app`.
///
/// CRITICAL: Calling `UNUserNotificationCenter::currentNotificationCenter()`
/// from an unbundled binary (`cargo tauri dev` or `cargo test`) aborts the
/// process with `NSInternalInconsistencyException`.
#[cfg(target_os = "macos")]
pub(crate) fn is_bundled_macos_app() -> bool {
    use objc2::rc::autoreleasepool;
    use objc2_foundation::NSBundle;

    autoreleasepool(|_| {
        let bundle = NSBundle::mainBundle();
        let has_bundle_id = bundle
            .bundleIdentifier()
            .is_some_and(|id| !id.to_string().trim().is_empty());
        if !has_bundle_id {
            return false;
        }
        bundle.bundleURL().path().is_some_and(|path| {
            let p = path.to_string();
            p.trim_end_matches('/').ends_with(".app")
        })
    })
}

#[cfg(target_os = "macos")]
fn schedule_macos_un_request(
    title: &str,
    subtitle: Option<&str>,
    body: &str,
    ephemeral_icon: Option<std::path::PathBuf>,
) {
    use std::sync::atomic::{AtomicU64, Ordering};

    use block2::RcBlock;
    use objc2::rc::autoreleasepool;
    use objc2_foundation::{NSArray, NSError, NSString, NSURL};
    use objc2_user_notifications::{
        UNMutableNotificationContent, UNNotificationAttachment, UNNotificationRequest,
        UNNotificationSound, UNUserNotificationCenter,
    };

    static NOTIF_SEQ: AtomicU64 = AtomicU64::new(1);

    autoreleasepool(|_| {
        let center = UNUserNotificationCenter::currentNotificationCenter();
        let content = UNMutableNotificationContent::new();
        content.setTitle(&NSString::from_str(title));
        if let Some(sub) = subtitle {
            content.setSubtitle(&NSString::from_str(sub));
        }
        content.setBody(&NSString::from_str(body));
        content.setSound(Some(&UNNotificationSound::defaultSound()));

        let mut attached_path: Option<std::path::PathBuf> = None;
        if let Some(icon_path) = ephemeral_icon {
            let path_str = icon_path.to_string_lossy();
            let file_url = NSURL::fileURLWithPath(&NSString::from_str(&path_str));
            let attach_id = NSString::from_str("agent-icon");
            // SAFETY: `options` is `None`; macOS infers `public.png` from the `.png`
            // extension and moves the ephemeral file into its attachment store.
            match unsafe {
                UNNotificationAttachment::attachmentWithIdentifier_URL_options_error(
                    &attach_id, &file_url, None,
                )
            } {
                Ok(attachment) => {
                    let attachments = NSArray::from_retained_slice(&[attachment]);
                    content.setAttachments(&attachments);
                    attached_path = Some(icon_path);
                }
                Err(err) => {
                    tracing::warn!(
                        error = %err.localizedDescription(),
                        "Failed to attach brand icon to macOS notification"
                    );
                    let _ = fs::remove_file(&icon_path);
                }
            }
        }

        let seq = NOTIF_SEQ.fetch_add(1, Ordering::Relaxed);
        let req_id = NSString::from_str(&format!("gato-notif-{}-{seq}", std::process::id()));
        let request =
            UNNotificationRequest::requestWithIdentifier_content_trigger(&req_id, &content, None);

        let cleanup_path = Mutex::new(attached_path);
        let completion = RcBlock::new(move |err: *mut NSError| {
            if !err.is_null() {
                autoreleasepool(|_| {
                    // SAFETY: macOS passes a valid non-null `NSError` pointer when scheduling fails.
                    let err_ref = unsafe { &*err };
                    tracing::warn!(
                        error = %err_ref.localizedDescription(),
                        "UNUserNotificationCenter failed to schedule notification"
                    );
                });
                if let Ok(mut guard) = cleanup_path.lock() {
                    if let Some(path) = guard.take() {
                        let _ = fs::remove_file(path);
                    }
                }
            }
        });
        center.addNotificationRequest_withCompletionHandler(&request, Some(&completion));
    });
}

#[cfg(target_os = "macos")]
fn send_macos_un_notification(title: &str, subtitle: Option<&str>, body: &str, tool: Option<&str>) {
    use std::sync::atomic::{AtomicBool, Ordering};

    use block2::RcBlock;
    use objc2::rc::autoreleasepool;
    use objc2::runtime::Bool;
    use objc2_foundation::NSError;
    use objc2_user_notifications::{UNAuthorizationOptions, UNUserNotificationCenter};

    static AUTH_REQUESTED: AtomicBool = AtomicBool::new(false);

    let ephemeral_icon = crate::notif_icons::write_ephemeral_icon_file(tool);

    if !AUTH_REQUESTED.swap(true, Ordering::AcqRel) {
        let title_owned = title.to_string();
        let subtitle_owned = subtitle.map(str::to_string);
        let body_owned = body.to_string();
        let icon_slot = Mutex::new(ephemeral_icon);

        autoreleasepool(|_| {
            let center = UNUserNotificationCenter::currentNotificationCenter();
            let options = UNAuthorizationOptions::Alert
                | UNAuthorizationOptions::Sound
                | UNAuthorizationOptions::Badge;
            let completion = RcBlock::new(move |granted: Bool, err: *mut NSError| {
                let icon = icon_slot.lock().ok().and_then(|mut g| g.take());
                if !err.is_null() {
                    autoreleasepool(|_| {
                        // SAFETY: macOS passes a valid non-null `NSError` pointer on error.
                        let err_ref = unsafe { &*err };
                        tracing::warn!(
                            error = %err_ref.localizedDescription(),
                            "UNUserNotificationCenter authorization failed"
                        );
                    });
                }
                if granted.as_bool() {
                    schedule_macos_un_request(
                        &title_owned,
                        subtitle_owned.as_deref(),
                        &body_owned,
                        icon,
                    );
                } else if let Some(path) = icon {
                    let _ = fs::remove_file(path);
                }
            });
            center.requestAuthorizationWithOptions_completionHandler(options, &completion);
        });
    } else {
        schedule_macos_un_request(title, subtitle, body, ephemeral_icon);
    }
}

#[cfg(target_os = "macos")]
fn detect_macos_notif_helper() -> Option<&'static str> {
    if binary_in_path("alerter") {
        Some("alerter")
    } else if binary_in_path("terminal-notifier") {
        Some("terminal-notifier")
    } else {
        None
    }
}

pub fn send_native_notification(title: &str, body: &str, tool: Option<&str>) -> Result<()> {
    let clean_title: String = title
        .chars()
        .filter(|c| !c.is_control() || *c == ' ')
        .take(120)
        .collect();
    let clean_body: String = body
        .chars()
        .filter(|c| !c.is_control() || *c == ' ' || *c == '\n')
        .take(400)
        .collect();

    if clean_title.trim().is_empty() && clean_body.trim().is_empty() {
        return Ok(());
    }

    #[cfg(target_os = "macos")]
    {
        let subtitle = sanitize_notification_subtitle(tool);

        // Tier 1: Bundled `.app` — native `UNUserNotificationCenter` + ephemeral brand PNG attachment.
        if is_bundled_macos_app() {
            send_macos_un_notification(&clean_title, subtitle.as_deref(), &clean_body, tool);
            return Ok(());
        }

        // Tier 2: Unbundled dev mode with optional `alerter` or `terminal-notifier` on `$PATH`.
        if let Some(helper) = detect_macos_notif_helper() {
            let icon_path = crate::notif_icons::ensure_cached_icon_file(tool);
            let args = build_macos_helper_args(
                helper,
                &clean_title,
                subtitle.as_deref(),
                &clean_body,
                icon_path.as_deref(),
            );
            let bin = env_path::resolve_binary(helper)
                .unwrap_or_else(|| std::path::PathBuf::from(helper));
            return spawn_detached(Command::new(bin).args(args));
        }

        // Tier 3: Unbundled fallback — argv-safe `osascript` with brand display name in `subtitle`.
        let args =
            build_osascript_notification_args(&clean_title, subtitle.as_deref(), &clean_body);
        spawn_detached(Command::new("osascript").args(args))
    }

    #[cfg(target_os = "linux")]
    {
        if let Some(bin) = env_path::resolve_binary("notify-send") {
            let icon_path = crate::notif_icons::ensure_cached_icon_file(tool);
            let args = build_notify_send_args(&clean_title, &clean_body, icon_path.as_deref());
            spawn_detached(Command::new(bin).args(args))
        } else {
            Ok(())
        }
    }

    #[cfg(not(any(target_os = "macos", target_os = "linux")))]
    {
        let _ = tool;
        Ok(())
    }
}

// ============================================================================
// 5. Direct Local Git Write, PR/CI & Workspace File Checkpoints Fallback
// ============================================================================

const GIT_WRITE_TIMEOUT: Duration = Duration::from_secs(20);
const GH_WRITE_TIMEOUT: Duration = Duration::from_secs(25);
const MAX_CHECKPOINTS_PER_SESSION: usize = 50;
const MAX_FAILED_LOGS_BYTES: usize = 200 * 1024;
static LOCAL_OP_SEQ: AtomicU64 = AtomicU64::new(1);

struct CommandOutput {
    success: bool,
    stdout: String,
    stderr: String,
}

fn run_command_full_with_timeout(
    cmd: &mut Command,
    stdin_bytes: Option<&[u8]>,
    timeout: Duration,
) -> Result<CommandOutput> {
    if stdin_bytes.is_some() {
        cmd.stdin(Stdio::piped());
    } else {
        cmd.stdin(Stdio::null());
    }
    cmd.stdout(Stdio::piped()).stderr(Stdio::piped());

    let mut child = cmd.spawn().context("failed to spawn subprocess")?;

    let stdin_writer = if let (Some(mut pipe), Some(data)) = (child.stdin.take(), stdin_bytes) {
        let payload = data.to_vec();
        Some(std::thread::spawn(move || {
            let _ = pipe.write_all(&payload);
            let _ = pipe.flush();
        }))
    } else {
        None
    };

    let stdout_pipe = child.stdout.take();
    let stderr_pipe = child.stderr.take();
    let stdout_reader = std::thread::spawn(move || {
        let mut buf = Vec::new();
        if let Some(p) = stdout_pipe {
            let _ = p.take(MAX_CMD_STDOUT_BYTES).read_to_end(&mut buf);
        }
        buf
    });
    let stderr_reader = std::thread::spawn(move || {
        let mut buf = Vec::new();
        if let Some(p) = stderr_pipe {
            let _ = p.take(256 * 1024).read_to_end(&mut buf);
        }
        buf
    });

    let deadline = Instant::now() + timeout;
    let status = loop {
        match child.try_wait() {
            Ok(Some(st)) => break st,
            Ok(None) => {
                if Instant::now() >= deadline {
                    let _ = child.kill();
                    let _ = child.wait();
                    drop(stdin_writer);
                    drop(stdout_reader);
                    drop(stderr_reader);
                    bail!("Command timed out after {}ms", timeout.as_millis());
                }
                std::thread::sleep(Duration::from_millis(12));
            }
            Err(e) => {
                let _ = child.kill();
                let _ = child.wait();
                return Err(e).context("failed waiting for subprocess");
            }
        }
    };

    if let Some(w) = stdin_writer {
        let _ = w.join();
    }
    let out_bytes = stdout_reader.join().unwrap_or_default();
    let err_bytes = stderr_reader.join().unwrap_or_default();

    Ok(CommandOutput {
        success: status.success(),
        stdout: String::from_utf8_lossy(&out_bytes).into_owned(),
        stderr: String::from_utf8_lossy(&err_bytes).into_owned(),
    })
}

fn run_git_full(
    repo: &Path,
    args: &[&str],
    stdin_bytes: Option<&[u8]>,
    extra_env: &[(&str, &str)],
) -> Result<CommandOutput> {
    if !repo.is_dir() {
        bail!("Repository path does not exist: {}", repo.display());
    }
    let mut cmd = Command::new(resolve_git_binary());
    cmd.env("PATH", env_path::enriched_path_os())
        .arg("-C")
        .arg(repo)
        .args(args);
    for (k, v) in extra_env {
        cmd.env(k, v);
    }
    run_command_full_with_timeout(&mut cmd, stdin_bytes, GIT_WRITE_TIMEOUT)
}

fn run_gh_full(repo: &Path, args: &[&str]) -> Result<CommandOutput> {
    let gh = resolve_gh_binary().ok_or_else(|| {
        anyhow!("GitHub CLI (`gh`) not found in PATH. Install `gh` to use PR/CI actions.")
    })?;
    if !repo.is_dir() {
        bail!("Repository path does not exist: {}", repo.display());
    }
    let mut cmd = Command::new(gh);
    cmd.env("PATH", env_path::enriched_path_os())
        .current_dir(repo)
        .args(args);
    run_command_full_with_timeout(&mut cmd, None, GH_WRITE_TIMEOUT)
}

/// Validate a repo-relative file path against absolute paths, parent traversal (`..`),
/// and control characters.
pub fn validate_repo_relative_path(raw: &str) -> Result<String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        bail!("File path cannot be empty");
    }
    if trimmed.chars().any(|c| c.is_control()) {
        bail!("File path contains control characters");
    }
    let p = Path::new(trimmed);
    if p.is_absolute() {
        bail!("Expected a repository-relative path, got absolute path");
    }
    for comp in p.components() {
        if matches!(
            comp,
            Component::ParentDir | Component::RootDir | Component::Prefix(_)
        ) {
            bail!("Invalid relative path '{trimmed}': traversal is not allowed");
        }
    }
    Ok(trimmed.to_string())
}

fn format_cmd_error(prefix: &str, out: &CommandOutput) -> anyhow::Error {
    let detail = if !out.stderr.trim().is_empty() {
        out.stderr.trim()
    } else if !out.stdout.trim().is_empty() {
        out.stdout.trim()
    } else {
        "command exited with non-zero status"
    };
    anyhow!("{prefix}: {detail}")
}

pub fn git_stage_local(
    repo: &Path,
    path: Option<&str>,
    hunk_patch: Option<&str>,
    all: bool,
) -> Result<OkResponse> {
    if let Some(patch) = hunk_patch.filter(|s| !s.trim().is_empty()) {
        let out = run_git_full(
            repo,
            &[
                "apply",
                "--cached",
                "--unidiff-zero",
                "--whitespace=nowarn",
                "-",
            ],
            Some(patch.as_bytes()),
            &[],
        )?;
        if !out.success {
            return Err(format_cmd_error("git stage hunk failed", &out));
        }
        return Ok(OkResponse { ok: true });
    }
    if all {
        let out = run_git_full(repo, &["add", "-A"], None, &[])?;
        if !out.success {
            return Err(format_cmd_error("git add -A failed", &out));
        }
        return Ok(OkResponse { ok: true });
    }
    let rel = validate_repo_relative_path(
        path.ok_or_else(|| anyhow!("Specify `path`, `hunkPatch`, or `all: true`"))?,
    )?;
    let out = run_git_full(repo, &["add", "--", &rel], None, &[])?;
    if !out.success {
        return Err(format_cmd_error("git stage failed", &out));
    }
    Ok(OkResponse { ok: true })
}

pub fn git_unstage_local(
    repo: &Path,
    path: Option<&str>,
    hunk_patch: Option<&str>,
    all: bool,
) -> Result<OkResponse> {
    if let Some(patch) = hunk_patch.filter(|s| !s.trim().is_empty()) {
        let out = run_git_full(
            repo,
            &[
                "apply",
                "--cached",
                "--reverse",
                "--unidiff-zero",
                "--whitespace=nowarn",
                "-",
            ],
            Some(patch.as_bytes()),
            &[],
        )?;
        if !out.success {
            return Err(format_cmd_error("git unstage hunk failed", &out));
        }
        return Ok(OkResponse { ok: true });
    }
    if all {
        let out = run_git_full(repo, &["reset", "HEAD"], None, &[])?;
        if !out.success {
            // Unborn HEAD fallback (initial commit with no HEAD yet).
            let fallback =
                run_git_full(repo, &["rm", "-r", "--cached", "--quiet", "."], None, &[])?;
            if !fallback.success {
                return Err(format_cmd_error("git unstage all failed", &out));
            }
        }
        return Ok(OkResponse { ok: true });
    }
    let rel = validate_repo_relative_path(
        path.ok_or_else(|| anyhow!("Specify `path`, `hunkPatch`, or `all: true`"))?,
    )?;
    let out = run_git_full(repo, &["reset", "HEAD", "--", &rel], None, &[])?;
    if !out.success {
        let fallback = run_git_full(repo, &["rm", "--cached", "--quiet", "--", &rel], None, &[])?;
        if !fallback.success {
            return Err(format_cmd_error("git unstage failed", &out));
        }
    }
    Ok(OkResponse { ok: true })
}

pub fn git_discard_local(repo: &Path, path: &str, hunk_patch: Option<&str>) -> Result<OkResponse> {
    if let Some(patch) = hunk_patch.filter(|s| !s.trim().is_empty()) {
        let out = run_git_full(
            repo,
            &[
                "apply",
                "--reverse",
                "--unidiff-zero",
                "--whitespace=nowarn",
                "-",
            ],
            Some(patch.as_bytes()),
            &[],
        )?;
        if !out.success {
            return Err(format_cmd_error("git discard hunk failed", &out));
        }
        return Ok(OkResponse { ok: true });
    }

    let rel = validate_repo_relative_path(path)?;
    let tracked = run_git_full(
        repo,
        &["ls-files", "--error-unmatch", "--", &rel],
        None,
        &[],
    )?
    .success;
    if tracked {
        let out = run_git_full(repo, &["checkout", "--", &rel], None, &[])?;
        if !out.success {
            return Err(format_cmd_error("git discard failed", &out));
        }
    } else {
        let target = repo.join(&rel);
        if target.exists() {
            let canon_repo = fs::canonicalize(repo)?;
            let canon_target = fs::canonicalize(&target)?;
            if !canon_target.starts_with(&canon_repo) || canon_target == canon_repo {
                bail!("Refusing to remove path outside repository");
            }
            if canon_target.is_dir() {
                fs::remove_dir_all(&canon_target)?;
            } else {
                fs::remove_file(&canon_target)?;
            }
        }
    }
    Ok(OkResponse { ok: true })
}

pub fn git_commit_local(repo: &Path, message: &str, amend: bool) -> Result<GitCommitResponse> {
    let trimmed = message.trim();
    if trimmed.is_empty() && !amend {
        bail!("Commit message cannot be empty");
    }
    let mut args: Vec<&str> = vec!["commit"];
    if amend {
        args.push("--amend");
        if trimmed.is_empty() {
            args.push("--no-edit");
        } else {
            args.push("-m");
            args.push(trimmed);
        }
    } else {
        args.push("-m");
        args.push(trimmed);
    }
    let out = run_git_full(repo, &args, None, &[])?;
    if !out.success {
        return Err(format_cmd_error("git commit failed", &out));
    }
    let sha = run_git_full(repo, &["rev-parse", "--short", "HEAD"], None, &[])
        .ok()
        .filter(|o| o.success)
        .map(|o| o.stdout.trim().to_string())
        .unwrap_or_default();
    let summary = run_git_full(repo, &["log", "-1", "--pretty=%s"], None, &[])
        .ok()
        .filter(|o| o.success)
        .map(|o| o.stdout.trim().to_string())
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| trimmed.lines().next().unwrap_or("").to_string());
    Ok(GitCommitResponse { sha, summary })
}

pub fn git_push_local(
    repo: &Path,
    force_with_lease: bool,
    set_upstream: bool,
) -> Result<GitPushResponse> {
    let mut owned_args: Vec<String> = vec!["push".to_string()];
    if force_with_lease {
        owned_args.push("--force-with-lease".to_string());
    }
    if set_upstream {
        let branch_out = run_git_full(repo, &["rev-parse", "--abbrev-ref", "HEAD"], None, &[])?;
        let branch = branch_out.stdout.trim();
        if branch_out.success && !branch.is_empty() && branch != "HEAD" {
            owned_args.push("-u".to_string());
            owned_args.push("origin".to_string());
            owned_args.push(branch.to_string());
        }
    }
    let arg_refs: Vec<&str> = owned_args.iter().map(String::as_str).collect();
    let out = run_git_full(repo, &arg_refs, None, &[])?;
    let combined = combine_stdout_stderr(&out);
    if !out.success {
        bail!("git push failed: {combined}");
    }
    Ok(GitPushResponse {
        ok: true,
        output: combined,
    })
}

pub fn git_get_conflicts_local(repo: &Path) -> Result<GitConflictsResponse> {
    let out = run_git_full(repo, &["diff", "--name-only", "--diff-filter=U"], None, &[])?;
    if !out.success {
        return Ok(GitConflictsResponse::default());
    }
    let files = out
        .stdout
        .lines()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
        .collect();
    Ok(GitConflictsResponse { files })
}

fn parse_github_run_id_from_url(url: &str) -> Option<u64> {
    let idx = url.find("/actions/runs/")?;
    let rest = &url[idx + "/actions/runs/".len()..];
    let digits: String = rest.chars().take_while(|c| c.is_ascii_digit()).collect();
    digits.parse::<u64>().ok()
}

pub fn git_get_pr_checks_local(repo: &Path) -> Result<GitPrChecksResponse> {
    let out = match run_gh_full(
        repo,
        &[
            "pr",
            "view",
            "--json",
            "number,title,url,state,statusCheckRollup",
        ],
    ) {
        Ok(o) => o,
        Err(_) => return Ok(GitPrChecksResponse::default()),
    };
    if !out.success {
        return Ok(GitPrChecksResponse::default());
    }
    let Ok(v) = serde_json::from_str::<serde_json::Value>(&out.stdout) else {
        return Ok(GitPrChecksResponse::default());
    };
    let pr_number = v.get("number").and_then(|x| x.as_u64());
    let pr_url = v.get("url").and_then(|x| x.as_str()).map(str::to_string);
    let pr_title = v.get("title").and_then(|x| x.as_str()).map(str::to_string);
    let state = v.get("state").and_then(|x| x.as_str()).map(str::to_string);

    let mut checks = Vec::new();
    if let Some(arr) = v.get("statusCheckRollup").and_then(|x| x.as_array()) {
        for item in arr {
            let name = item
                .get("name")
                .or_else(|| item.get("context"))
                .and_then(|x| x.as_str())
                .unwrap_or("check")
                .to_string();
            let status = item
                .get("status")
                .or_else(|| item.get("state"))
                .and_then(|x| x.as_str())
                .unwrap_or("unknown")
                .to_ascii_lowercase();
            let conclusion = item
                .get("conclusion")
                .and_then(|x| x.as_str())
                .filter(|s| !s.is_empty())
                .or_else(|| {
                    item.get("state")
                        .and_then(|x| x.as_str())
                        .filter(|s| !s.is_empty())
                })
                .map(|s| s.to_ascii_lowercase());
            let url = item
                .get("detailsUrl")
                .or_else(|| item.get("targetUrl"))
                .and_then(|x| x.as_str())
                .filter(|s| !s.is_empty())
                .map(str::to_string);
            let run_id = url.as_deref().and_then(parse_github_run_id_from_url);
            checks.push(PrCheckItem {
                name,
                status,
                conclusion,
                run_id,
                url,
            });
        }
    }

    Ok(GitPrChecksResponse {
        pr_number,
        pr_url,
        pr_title,
        state,
        checks,
    })
}

pub fn git_get_failed_check_logs_local(
    repo: &Path,
    run_id: Option<u64>,
) -> Result<GitFailedCheckLogsResponse> {
    let resolved_run_id = match run_id {
        Some(id) => id,
        None => {
            // 1. Inspect current PR's failing checks for a workflow run_id.
            let pr = git_get_pr_checks_local(repo)?;
            let from_pr = pr.checks.iter().find_map(|c| {
                let failed = matches!(
                    c.conclusion.as_deref(),
                    Some("failure" | "timed_out" | "cancelled" | "action_required" | "error")
                );
                if failed {
                    c.run_id
                } else {
                    None
                }
            });
            if let Some(id) = from_pr {
                id
            } else {
                // 2. Fallback: latest failed GitHub Actions run on the current branch.
                let branch = run_git_full(repo, &["rev-parse", "--abbrev-ref", "HEAD"], None, &[])
                    .ok()
                    .filter(|o| o.success)
                    .map(|o| o.stdout.trim().to_string())
                    .filter(|b| !b.is_empty() && b != "HEAD");
                let mut list_args = vec![
                    "run",
                    "list",
                    "--status",
                    "failure",
                    "--limit",
                    "1",
                    "--json",
                    "databaseId",
                ];
                let branch_ref;
                if let Some(ref b) = branch {
                    branch_ref = b.as_str();
                    list_args.push("--branch");
                    list_args.push(branch_ref);
                }
                let list_out = run_gh_full(repo, &list_args)?;
                let parsed: serde_json::Value =
                    serde_json::from_str(&list_out.stdout).unwrap_or_default();
                parsed
                    .as_array()
                    .and_then(|arr| arr.first())
                    .and_then(|row| row.get("databaseId"))
                    .and_then(|id| id.as_u64())
                    .ok_or_else(|| anyhow!("No failed GitHub Actions run found for this branch"))?
            }
        }
    };

    let run_id_str = resolved_run_id.to_string();
    let out = run_gh_full(repo, &["run", "view", &run_id_str, "--log-failed"])?;
    if !out.success {
        return Err(format_cmd_error("gh run view --log-failed failed", &out));
    }

    let mut logs = out.stdout;
    if logs.len() > MAX_FAILED_LOGS_BYTES {
        let mut start = logs.len() - MAX_FAILED_LOGS_BYTES;
        while start < logs.len() && !logs.is_char_boundary(start) {
            start += 1;
        }
        logs = format!("...[truncated earlier log lines]...\n{}", &logs[start..]);
    }
    let summary = format!("Failed check logs for GitHub Actions run #{resolved_run_id}");
    Ok(GitFailedCheckLogsResponse { logs, summary })
}

pub fn git_create_pr_local(
    repo: &Path,
    title: &str,
    body: Option<&str>,
    base: Option<&str>,
    draft: bool,
) -> Result<GitCreatePrResponse> {
    let trimmed_title = title.trim();
    if trimmed_title.is_empty() {
        bail!("Pull request title cannot be empty");
    }
    let body_str = body.unwrap_or("");
    let mut args = vec!["pr", "create", "--title", trimmed_title, "--body", body_str];
    let base_clean = base.and_then(validate_git_ref_arg);
    if let Some(b) = base_clean {
        args.push("--base");
        args.push(b);
    }
    if draft {
        args.push("--draft");
    }
    let out = run_gh_full(repo, &args)?;
    if !out.success {
        return Err(format_cmd_error("gh pr create failed", &out));
    }
    let url = out
        .stdout
        .lines()
        .rev()
        .map(str::trim)
        .find(|l| l.starts_with("http://") || l.starts_with("https://"))
        .unwrap_or_else(|| out.stdout.trim())
        .to_string();
    let number = url
        .rsplit('/')
        .next()
        .and_then(|seg| seg.parse::<u64>().ok());
    Ok(GitCreatePrResponse { url, number })
}

pub fn git_merge_pr_local(
    repo: &Path,
    method: Option<&str>,
    delete_branch: bool,
) -> Result<GitMergePrResponse> {
    let method_flag = match method
        .map(str::trim)
        .unwrap_or("squash")
        .to_ascii_lowercase()
        .as_str()
    {
        "merge" => "--merge",
        "rebase" => "--rebase",
        "squash" | "" => "--squash",
        other => bail!("Unsupported PR merge method '{other}' (expected squash, merge, or rebase)"),
    };
    let mut args = vec!["pr", "merge", method_flag];
    if delete_branch {
        args.push("--delete-branch");
    }
    let out = run_gh_full(repo, &args)?;
    let combined = combine_stdout_stderr(&out);
    if !out.success {
        bail!("gh pr merge failed: {combined}");
    }
    Ok(GitMergePrResponse {
        ok: true,
        output: combined,
    })
}

fn combine_stdout_stderr(out: &CommandOutput) -> String {
    let s = out.stdout.trim();
    let e = out.stderr.trim();
    match (s.is_empty(), e.is_empty()) {
        (true, true) => String::new(),
        (false, true) => s.to_string(),
        (true, false) => e.to_string(),
        (false, false) => format!("{s}\n{e}"),
    }
}

// ============================================================================
// 6. Local Workspace File Checkpoints (`git write-tree` with temp index)
// ============================================================================

fn checkpoint_store_path(app_dir: &Path, session_id: &str) -> PathBuf {
    let safe_id: String = session_id
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '-' || c == '_' {
                c
            } else {
                '_'
            }
        })
        .take(120)
        .collect();
    app_dir
        .join(DESKTOP_STATE_DIR)
        .join("checkpoints")
        .join(format!("{safe_id}.json"))
}

pub fn list_workspace_checkpoints_local(
    app_dir: &Path,
    session_id: &str,
) -> WorkspaceCheckpointsResponse {
    let path = checkpoint_store_path(app_dir, session_id);
    let checkpoints = fs::read_to_string(&path)
        .ok()
        .and_then(|raw| serde_json::from_str::<Vec<WorkspaceCheckpoint>>(&raw).ok())
        .unwrap_or_default();
    WorkspaceCheckpointsResponse { checkpoints }
}

fn save_workspace_checkpoints_local(
    app_dir: &Path,
    session_id: &str,
    checkpoints: &[WorkspaceCheckpoint],
) -> Result<()> {
    let path = checkpoint_store_path(app_dir, session_id);
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)?;
    }
    let json = serde_json::to_string_pretty(checkpoints)?;
    fs::write(&path, json)?;
    Ok(())
}

pub fn create_workspace_checkpoint_local(
    app_dir: &Path,
    session_id: &str,
    repo: &Path,
    label: Option<&str>,
) -> Result<CreateCheckpointResponse> {
    if !repo.is_dir() {
        bail!("Workspace directory does not exist: {}", repo.display());
    }
    let seq = LOCAL_OP_SEQ.fetch_add(1, Ordering::Relaxed);
    let tmp_index =
        std::env::temp_dir().join(format!("gato-ckpt-idx-{}-{seq}", std::process::id()));
    struct RemoveTmpIndex(PathBuf);
    impl Drop for RemoveTmpIndex {
        fn drop(&mut self) {
            let _ = fs::remove_file(&self.0);
        }
    }
    let _cleanup = RemoveTmpIndex(tmp_index.clone());
    let tmp_index_str = tmp_index.to_string_lossy().into_owned();
    let idx_env = [("GIT_INDEX_FILE", tmp_index_str.as_str())];

    // Seed temporary index from HEAD (if it exists) without touching real `.git/index`.
    let _ = run_git_full(repo, &["read-tree", "HEAD"], None, &idx_env);
    let add_out = run_git_full(repo, &["add", "-A"], None, &idx_env)?;
    if !add_out.success {
        return Err(format_cmd_error("checkpoint git add failed", &add_out));
    }
    let tree_out = run_git_full(repo, &["write-tree"], None, &idx_env)?;
    if !tree_out.success {
        return Err(format_cmd_error(
            "checkpoint git write-tree failed",
            &tree_out,
        ));
    }
    let tree_sha = tree_out.stdout.trim().to_string();
    if tree_sha.is_empty() {
        bail!("git write-tree returned empty SHA");
    }

    let dirty_files = run_git_full(repo, &["status", "--porcelain"], None, &[])
        .ok()
        .filter(|o| o.success)
        .map(|o| o.stdout.lines().filter(|l| !l.trim().is_empty()).count())
        .unwrap_or(0);

    let now_secs = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0);
    let created_at = format_unix_secs_iso8601(now_secs);
    let id = format!("ckpt-{now_secs}-{seq}");
    let label_str = label
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
        .unwrap_or_else(|| format!("Checkpoint ({dirty_files} dirty)"));

    let checkpoint = WorkspaceCheckpoint {
        id,
        tree_sha,
        label: label_str,
        created_at,
        dirty_files,
    };

    let mut list = list_workspace_checkpoints_local(app_dir, session_id).checkpoints;
    list.push(checkpoint.clone());
    if list.len() > MAX_CHECKPOINTS_PER_SESSION {
        let excess = list.len() - MAX_CHECKPOINTS_PER_SESSION;
        list.drain(0..excess);
    }
    save_workspace_checkpoints_local(app_dir, session_id, &list)?;

    Ok(CreateCheckpointResponse { checkpoint })
}

pub fn restore_workspace_checkpoint_local(
    app_dir: &Path,
    session_id: &str,
    repo: &Path,
    checkpoint_id: &str,
) -> Result<RestoreCheckpointResponse> {
    let list = list_workspace_checkpoints_local(app_dir, session_id).checkpoints;
    let ckpt = list
        .iter()
        .find(|c| c.id == checkpoint_id)
        .ok_or_else(|| anyhow!("Workspace checkpoint '{checkpoint_id}' not found"))?;
    let tree_sha = validate_git_ref_arg(&ckpt.tree_sha)
        .ok_or_else(|| anyhow!("Invalid checkpoint tree SHA"))?;

    let seq = LOCAL_OP_SEQ.fetch_add(1, Ordering::Relaxed);
    let tmp_index =
        std::env::temp_dir().join(format!("gato-ckpt-restore-{}-{seq}", std::process::id()));
    struct RemoveTmpIndex(PathBuf);
    impl Drop for RemoveTmpIndex {
        fn drop(&mut self) {
            let _ = fs::remove_file(&self.0);
        }
    }
    let _cleanup = RemoveTmpIndex(tmp_index.clone());
    let tmp_index_str = tmp_index.to_string_lossy().into_owned();
    let idx_env = [("GIT_INDEX_FILE", tmp_index_str.as_str())];

    // Snapshot current workspace paths to remove files added after the checkpoint.
    let _ = run_git_full(repo, &["read-tree", "HEAD"], None, &idx_env);
    let _ = run_git_full(repo, &["add", "-A"], None, &idx_env);
    let cur_tree = run_git_full(repo, &["write-tree"], None, &idx_env)
        .ok()
        .filter(|o| o.success)
        .map(|o| o.stdout.trim().to_string())
        .unwrap_or_default();

    let mut files_to_remove: Vec<String> = Vec::new();
    let mut restored_files = 0usize;
    if !cur_tree.is_empty() && cur_tree != tree_sha {
        if let Ok(diff) = run_git_full(
            repo,
            &["diff-tree", "-r", "--name-status", tree_sha, &cur_tree],
            None,
            &[],
        ) {
            if diff.success {
                for line in diff.stdout.lines() {
                    let mut parts = line.split('\t');
                    let Some(status) = parts.next() else {
                        continue;
                    };
                    let Some(rel) = parts.next() else {
                        continue;
                    };
                    restored_files += 1;
                    // File was added AFTER the checkpoint -> remove on restore.
                    if status.starts_with('A') && !rel.starts_with(".aoe-uploads/") {
                        files_to_remove.push(rel.to_string());
                    }
                }
            }
        }
    }

    // Load checkpoint tree into temporary index and write all files back to worktree.
    let read_out = run_git_full(repo, &["read-tree", "--empty"], None, &idx_env)?;
    if !read_out.success {
        return Err(format_cmd_error(
            "checkpoint read-tree empty failed",
            &read_out,
        ));
    }
    let load_out = run_git_full(repo, &["read-tree", tree_sha], None, &idx_env)?;
    if !load_out.success {
        return Err(format_cmd_error("checkpoint read-tree failed", &load_out));
    }
    let co_out = run_git_full(repo, &["checkout-index", "-a", "-f"], None, &idx_env)?;
    if !co_out.success {
        return Err(format_cmd_error(
            "checkpoint checkout-index failed",
            &co_out,
        ));
    }

    let canon_repo = fs::canonicalize(repo).ok();
    for rel in files_to_remove {
        if let Ok(safe_rel) = validate_repo_relative_path(&rel) {
            let p = repo.join(&safe_rel);
            if let (Some(ref root), Ok(canon_p)) = (&canon_repo, fs::canonicalize(&p)) {
                if canon_p.starts_with(root) && canon_p != *root && canon_p.is_file() {
                    let _ = fs::remove_file(&canon_p);
                }
            }
        }
    }

    Ok(RestoreCheckpointResponse {
        ok: true,
        restored_files,
    })
}

// ============================================================================
// 7. Notification Sounds, Local Config Update & Desktop Caffeinate Fallback
// ============================================================================

const MAX_CONCURRENT_SOUNDS: usize = 4;
static ACTIVE_SOUND_PLAYS: AtomicUsize = AtomicUsize::new(0);

#[cfg(target_os = "macos")]
const MACOS_BUILTIN_SOUNDS: &[&str] = &[
    "Glass.aiff",
    "Ping.aiff",
    "Pop.aiff",
    "Submarine.aiff",
    "Hero.aiff",
    "Funk.aiff",
    "Purr.aiff",
    "Tink.aiff",
];

fn is_safe_sound_filename(name: &str) -> bool {
    let trimmed = name.trim();
    if trimmed.is_empty() || trimmed.starts_with('-') || trimmed.contains("..") {
        return false;
    }
    let mut comps = Path::new(trimmed).components();
    matches!(
        (comps.next(), comps.next()),
        (Some(Component::Normal(_)), None)
    )
}

fn read_selected_sound_from_config(app_dir: &Path) -> String {
    let raw = match fs::read_to_string(app_dir.join("config.toml")) {
        Ok(s) => s,
        Err(_) => return String::new(),
    };
    let Ok(doc) = toml::from_str::<toml::Value>(&raw) else {
        return String::new();
    };
    doc.get("sound")
        .and_then(|s| s.as_table())
        .and_then(|t| {
            t.get("on_waiting")
                .or_else(|| t.get("on_idle"))
                .or_else(|| t.get("selected"))
        })
        .and_then(|v| v.as_str())
        .map(str::trim)
        .unwrap_or("")
        .to_string()
}

pub fn list_notification_sounds_local(app_dir: &Path) -> NotificationSoundsResponse {
    let mut sounds = Vec::new();
    let sounds_dir = app_dir.join("sounds");
    if let Ok(entries) = fs::read_dir(&sounds_dir) {
        for entry in entries.flatten() {
            let path = entry.path();
            if !path.is_file() {
                continue;
            }
            let ext = path
                .extension()
                .and_then(|e| e.to_str())
                .map(|s| s.to_ascii_lowercase())
                .unwrap_or_default();
            if matches!(ext.as_str(), "wav" | "ogg" | "aiff" | "mp3" | "m4a") {
                if let Some(name) = path.file_name().and_then(|n| n.to_str()) {
                    sounds.push(name.to_string());
                }
            }
        }
    }
    sounds.sort();

    #[cfg(target_os = "macos")]
    if sounds.is_empty() {
        for name in MACOS_BUILTIN_SOUNDS {
            if Path::new("/System/Library/Sounds").join(name).is_file() {
                sounds.push((*name).to_string());
            }
        }
    }

    let mut selected = read_selected_sound_from_config(app_dir);
    if selected.is_empty() {
        selected = sounds.first().cloned().unwrap_or_default();
    }
    NotificationSoundsResponse { sounds, selected }
}

pub fn resolve_sound_file_path(app_dir: &Path, requested: Option<&str>) -> Option<PathBuf> {
    let candidate = requested
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
        .or_else(|| {
            let info = list_notification_sounds_local(app_dir);
            if !info.selected.is_empty() {
                Some(info.selected)
            } else {
                info.sounds.into_iter().next()
            }
        })?;

    if !is_safe_sound_filename(&candidate) {
        return None;
    }

    let sounds_dir = app_dir.join("sounds");
    let direct = sounds_dir.join(&candidate);
    if direct.is_file() {
        return Some(direct);
    }
    for ext in ["wav", "ogg", "aiff", "mp3"] {
        let with_ext = sounds_dir.join(format!("{candidate}.{ext}"));
        if with_ext.is_file() {
            return Some(with_ext);
        }
    }

    #[cfg(target_os = "macos")]
    {
        let sys_dir = Path::new("/System/Library/Sounds");
        let direct_sys = sys_dir.join(&candidate);
        if direct_sys.is_file() {
            return Some(direct_sys);
        }
        let with_aiff = sys_dir.join(format!("{candidate}.aiff"));
        if with_aiff.is_file() {
            return Some(with_aiff);
        }
    }

    None
}

/// Play a notification sound asynchronously without blocking the caller or UI thread.
pub fn play_notification_sound_local(app_dir: &Path, sound: Option<&str>) -> Result<OkResponse> {
    let Some(path) = resolve_sound_file_path(app_dir, sound) else {
        return Ok(OkResponse { ok: false });
    };

    if ACTIVE_SOUND_PLAYS
        .fetch_update(Ordering::AcqRel, Ordering::Acquire, |cur| {
            (cur < MAX_CONCURRENT_SOUNDS).then_some(cur + 1)
        })
        .is_err()
    {
        return Ok(OkResponse { ok: true });
    }

    let path_str = path.to_string_lossy().into_owned();
    std::thread::spawn(move || {
        struct SlotDrop;
        impl Drop for SlotDrop {
            fn drop(&mut self) {
                ACTIVE_SOUND_PLAYS.fetch_sub(1, Ordering::AcqRel);
            }
        }
        let _guard = SlotDrop;

        #[cfg(target_os = "macos")]
        let child_res = Command::new("afplay")
            .arg(&path_str)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn();

        #[cfg(target_os = "linux")]
        let child_res = {
            let ext = Path::new(&path_str)
                .extension()
                .and_then(|e| e.to_str())
                .unwrap_or("wav");
            if ext.eq_ignore_ascii_case("ogg") {
                if let Some(bin) = env_path::resolve_binary("paplay") {
                    Command::new(bin)
                        .arg(&path_str)
                        .stdin(Stdio::null())
                        .stdout(Stdio::null())
                        .stderr(Stdio::null())
                        .spawn()
                } else if let Some(bin) = env_path::resolve_binary("aplay") {
                    Command::new(bin)
                        .arg(&path_str)
                        .stdin(Stdio::null())
                        .stdout(Stdio::null())
                        .stderr(Stdio::null())
                        .spawn()
                } else {
                    return;
                }
            } else if let Some(bin) =
                env_path::resolve_binary("paplay").or_else(|| env_path::resolve_binary("aplay"))
            {
                Command::new(bin)
                    .arg(&path_str)
                    .stdin(Stdio::null())
                    .stdout(Stdio::null())
                    .stderr(Stdio::null())
                    .spawn()
            } else {
                return;
            }
        };

        #[cfg(not(any(target_os = "macos", target_os = "linux")))]
        let child_res: std::io::Result<Child> = {
            let _ = path_str;
            Err(std::io::Error::new(
                std::io::ErrorKind::Unsupported,
                "unsupported OS",
            ))
        };

        if let Ok(mut ch) = child_res {
            let deadline = Instant::now() + Duration::from_secs(12);
            loop {
                match ch.try_wait() {
                    Ok(Some(_)) | Err(_) => break,
                    Ok(None) if Instant::now() >= deadline => {
                        let _ = ch.kill();
                        let _ = ch.wait();
                        break;
                    }
                    Ok(None) => std::thread::sleep(Duration::from_millis(25)),
                }
            }
        }
    });

    Ok(OkResponse { ok: true })
}

/// Convert a dotted setting key (e.g. `"session.prevent_sleep_when_active"`) and JSON value
/// into a nested JSON object suitable for `PATCH /api/settings`.
pub fn build_settings_patch_json(key: &str, value: serde_json::Value) -> Result<serde_json::Value> {
    let trimmed = key.trim();
    if trimmed.is_empty() {
        bail!("Setting key cannot be empty");
    }
    let parts: Vec<&str> = trimmed.split('.').collect();
    if parts.iter().any(|p| p.trim().is_empty()) {
        bail!("Invalid setting key '{key}'");
    }
    let mut cur = value;
    for seg in parts.into_iter().rev() {
        let mut obj = serde_json::Map::new();
        obj.insert(seg.trim().to_string(), cur);
        cur = serde_json::Value::Object(obj);
    }
    Ok(cur)
}

/// Local fallback: update a dotted key inside `<app_dir>/config.toml` when `gato serve` is offline.
pub fn update_local_config_toml_setting(
    app_dir: &Path,
    key: &str,
    value: &serde_json::Value,
) -> Result<()> {
    let parts: Vec<&str> = key.trim().split('.').collect();
    if parts.is_empty() || parts.iter().any(|p| p.trim().is_empty()) {
        bail!("Invalid setting key '{key}'");
    }
    let toml_val = json_to_toml_value(value)
        .ok_or_else(|| anyhow!("Cannot encode setting value for '{key}' as TOML"))?;

    let config_path = app_dir.join("config.toml");
    let mut doc: toml::Value = fs::read_to_string(&config_path)
        .ok()
        .and_then(|raw| toml::from_str(&raw).ok())
        .unwrap_or_else(|| toml::Value::Table(toml::map::Map::new()));

    let mut cursor = &mut doc;
    for &seg in &parts[..parts.len() - 1] {
        let tbl = cursor
            .as_table_mut()
            .ok_or_else(|| anyhow!("Config path conflict at '{seg}'"))?;
        cursor = tbl
            .entry(seg.to_string())
            .or_insert_with(|| toml::Value::Table(toml::map::Map::new()));
    }
    let last = parts[parts.len() - 1];
    let tbl = cursor
        .as_table_mut()
        .ok_or_else(|| anyhow!("Config parent for '{last}' is not a table"))?;
    tbl.insert(last.to_string(), toml_val);

    if let Some(parent) = config_path.parent() {
        fs::create_dir_all(parent)?;
    }
    let rendered = toml::to_string_pretty(&doc)?;
    fs::write(&config_path, rendered)?;
    Ok(())
}

fn json_to_toml_value(v: &serde_json::Value) -> Option<toml::Value> {
    match v {
        serde_json::Value::Null => None,
        serde_json::Value::Bool(b) => Some(toml::Value::Boolean(*b)),
        serde_json::Value::Number(n) => {
            if let Some(i) = n.as_i64() {
                Some(toml::Value::Integer(i))
            } else {
                n.as_f64().map(toml::Value::Float)
            }
        }
        serde_json::Value::String(s) => Some(toml::Value::String(s.clone())),
        serde_json::Value::Array(arr) => {
            let items: Option<Vec<toml::Value>> = arr.iter().map(json_to_toml_value).collect();
            items.map(toml::Value::Array)
        }
        serde_json::Value::Object(map) => {
            let mut tbl = toml::map::Map::new();
            for (k, val) in map {
                if let Some(tv) = json_to_toml_value(val) {
                    tbl.insert(k.clone(), tv);
                }
            }
            Some(toml::Value::Table(tbl))
        }
    }
}

pub fn read_local_prevent_sleep(app_dir: &Path) -> bool {
    fs::read_to_string(app_dir.join("config.toml"))
        .ok()
        .and_then(|raw| toml::from_str::<toml::Value>(&raw).ok())
        .and_then(|doc| {
            doc.get("session")
                .and_then(|s| s.get("prevent_sleep_when_active"))
                .and_then(|v| v.as_bool())
        })
        .unwrap_or(false)
}

/// Optional desktop-owned sleep-inhibitor process (`caffeinate -i -w <pid>` on macOS,
/// `systemd-inhibit` on Linux) used as fallback when `gato serve` isn't holding one.
pub struct DesktopCaffeinate {
    child: Mutex<Option<Child>>,
}

impl Default for DesktopCaffeinate {
    fn default() -> Self {
        Self::new()
    }
}

impl DesktopCaffeinate {
    pub fn new() -> Self {
        Self {
            child: Mutex::new(None),
        }
    }

    pub fn is_active(&self) -> bool {
        let Ok(mut guard) = self.child.lock() else {
            return false;
        };
        if let Some(ref mut ch) = *guard {
            match ch.try_wait() {
                Ok(None) => return true,
                _ => *guard = None,
            }
        }
        false
    }

    pub fn set_enabled(&self, enabled: bool) -> bool {
        let Ok(mut guard) = self.child.lock() else {
            return false;
        };
        if !enabled {
            if let Some(mut ch) = guard.take() {
                let _ = ch.kill();
                let _ = ch.wait();
            }
            return false;
        }
        if let Some(ref mut ch) = *guard {
            if matches!(ch.try_wait(), Ok(None)) {
                return true;
            }
            *guard = None;
        }

        #[cfg(target_os = "macos")]
        let spawned = Command::new("caffeinate")
            .args(["-i", "-w", &std::process::id().to_string()])
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .ok();

        #[cfg(target_os = "linux")]
        let spawned = env_path::resolve_binary("systemd-inhibit").and_then(|bin| {
            Command::new(bin)
                .args([
                    "--what=idle:sleep",
                    "--who=Gato Desktop",
                    "--why=Keep awake while AI agents are active",
                    "cat",
                ])
                .stdin(Stdio::piped())
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .spawn()
                .ok()
        });

        #[cfg(not(any(target_os = "macos", target_os = "linux")))]
        let spawned: Option<Child> = None;

        *guard = spawned;
        guard.is_some()
    }

    pub fn stop_sync(&self) {
        let _ = self.set_enabled(false);
    }
}

impl Drop for DesktopCaffeinate {
    fn drop(&mut self) {
        self.stop_sync();
    }
}

// ============================================================================
// Theme-Matched Embedded Lazygit Config Overlay (#53 / #56 Section A.2)
// ============================================================================

pub const LAZYGIT_THEME_FILENAME: &str = "lazygit-theme.yml";
static LAZYGIT_TMP_SEQ: AtomicU64 = AtomicU64::new(1);

pub fn lazygit_theme_path(app_dir: &Path) -> PathBuf {
    app_dir.join(DESKTOP_STATE_DIR).join(LAZYGIT_THEME_FILENAME)
}

fn sanitize_yaml_hex(raw: &str, fallback: &str) -> String {
    let trimmed = raw.trim();
    if let Some(hex) = trimmed.strip_prefix('#') {
        if (hex.len() == 3 || hex.len() == 6) && hex.bytes().all(|b| b.is_ascii_hexdigit()) {
            return format!("#{hex}");
        }
    }
    fallback.to_string()
}

fn user_lazygit_config_candidates() -> Vec<PathBuf> {
    let mut candidates = Vec::new();
    if let Some(cfg) = dirs::config_dir() {
        candidates.push(cfg.join("lazygit").join("config.yml"));
    }
    if let Some(home) = dirs::home_dir() {
        let p = home.join(".config").join("lazygit").join("config.yml");
        if !candidates.contains(&p) {
            candidates.push(p);
        }
    }
    candidates
}

fn user_lazygit_config_has_custom_pagers() -> bool {
    if let Ok(env_val) = std::env::var("LG_CONFIG_FILE") {
        for entry in env_val.split(',').map(str::trim).filter(|s| !s.is_empty()) {
            if let Ok(content) = fs::read_to_string(entry) {
                if content.lines().any(|l| {
                    let t = l.trim_start();
                    !t.starts_with('#') && (t.starts_with("pagers:") || t.starts_with("pager:"))
                }) {
                    return true;
                }
            }
        }
    }
    for cand in user_lazygit_config_candidates() {
        if let Ok(content) = fs::read_to_string(&cand) {
            if content.lines().any(|l| {
                let t = l.trim_start();
                !t.starts_with('#') && (t.starts_with("pagers:") || t.starts_with("pager:"))
            }) {
                return true;
            }
        }
    }
    false
}

/// Render Gato Desktop's embedded Lazygit theme overlay YAML cleanly from theme
/// colors & appearance settings.
pub fn render_lazygit_theme_yaml(input: &LazygitThemeInput, enable_delta: bool) -> String {
    let accent = sanitize_yaml_hex(&input.accent, "#7e9cd8");
    let border = sanitize_yaml_hex(&input.border, "#54546d");
    let waiting = sanitize_yaml_hex(&input.waiting, "#dca561");
    let selection = sanitize_yaml_hex(&input.selection, "#2d4f67");
    let session_selection = sanitize_yaml_hex(&input.session_selection, "#2a2a37");
    let diff_delete = sanitize_yaml_hex(&input.diff_delete, "#c34043");
    let appearance = if input.is_light { "light" } else { "dark" };
    let nerd_ver = if input.nerd_font { "3" } else { "" };

    let mut lines = vec![
        format!("# gato-lazygit-theme appearance={appearance}"),
        "gui:".to_string(),
        "  border: rounded".to_string(),
        "  mouseEvents: true".to_string(),
        "  showRandomTip: false".to_string(),
        "  showCommandLog: false".to_string(),
        "  showBottomLine: true".to_string(),
        "  splitDiff: auto".to_string(),
        "  portraitMode: auto".to_string(),
        "  scrollOffMargin: 2".to_string(),
        format!("  nerdFontsVersion: \"{nerd_ver}\""),
        "  theme:".to_string(),
        "    activeBorderColor:".to_string(),
        format!("      - \"{accent}\""),
        "      - bold".to_string(),
        "    inactiveBorderColor:".to_string(),
        format!("      - \"{border}\""),
        "    searchingActiveBorderColor:".to_string(),
        format!("      - \"{waiting}\""),
        "      - bold".to_string(),
        "    optionsTextColor:".to_string(),
        format!("      - \"{accent}\""),
        "    selectedLineBgColor:".to_string(),
        format!("      - \"{selection}\""),
        "    inactiveViewSelectedLineBgColor:".to_string(),
        format!("      - \"{session_selection}\""),
        "    unstagedChangesColor:".to_string(),
        format!("      - \"{diff_delete}\""),
        "    markedBaseCommitBgColor:".to_string(),
        format!("      - \"{waiting}\""),
        "    cherryPickedCommitFgColor:".to_string(),
        format!("      - \"{accent}\""),
        "    defaultFgColor:".to_string(),
        "      - default".to_string(),
        "quitOnTopLevelReturn: false".to_string(),
        "confirmOnQuit: false".to_string(),
    ];

    if enable_delta {
        let delta_flag = if input.is_light { "--light" } else { "--dark" };
        lines.push("git:".to_string());
        lines.push("  pagers:".to_string());
        lines.push("    - colorArg: always".to_string());
        lines.push(format!("      pager: delta {delta_flag} --paging=never"));
    }

    let mut out = lines.join("\n");
    out.push('\n');
    out
}

/// Atomically write `<app_dir>/desktop-state/lazygit-theme.yml`.
pub fn write_lazygit_theme_yaml(app_dir: &Path, input: &LazygitThemeInput) -> Result<PathBuf> {
    let enable_delta =
        env_path::resolve_binary("delta").is_some() && !user_lazygit_config_has_custom_pagers();
    let content = render_lazygit_theme_yaml(input, enable_delta);
    write_lazygit_theme_bytes_atomic(app_dir, content.as_bytes())
}

fn write_lazygit_theme_bytes_atomic(app_dir: &Path, bytes: &[u8]) -> Result<PathBuf> {
    let state_dir = app_dir.join(DESKTOP_STATE_DIR);
    fs::create_dir_all(&state_dir).with_context(|| {
        format!(
            "failed to create desktop state directory {}",
            state_dir.display()
        )
    })?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = fs::set_permissions(&state_dir, fs::Permissions::from_mode(0o700));
    }

    let dest = lazygit_theme_path(app_dir);
    if fs::read(&dest).ok().as_deref() == Some(bytes) {
        return Ok(dest);
    }

    let seq = LAZYGIT_TMP_SEQ.fetch_add(1, Ordering::Relaxed);
    let tmp = state_dir.join(format!(".lazygit-theme.{}.{}.tmp", std::process::id(), seq));
    {
        let mut f = fs::File::create(&tmp)
            .with_context(|| format!("failed to create temp theme file {}", tmp.display()))?;
        f.write_all(bytes)
            .with_context(|| format!("failed to write temp theme file {}", tmp.display()))?;
        let _ = f.sync_all();
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = fs::set_permissions(&tmp, fs::Permissions::from_mode(0o600));
    }
    if let Err(err) = fs::rename(&tmp, &dest) {
        let _ = fs::remove_file(&tmp);
        return Err(err).with_context(|| {
            format!(
                "failed to atomically replace lazygit theme {}",
                dest.display()
            )
        });
    }
    Ok(dest)
}

/// Ensure `<app_dir>/desktop-state/lazygit-theme.yml` exists, falling back to
/// the active theme in `<app_dir>/config.toml` if the UI hasn't synced yet.
pub fn ensure_lazygit_theme_file(app_dir: &Path) -> Option<PathBuf> {
    let dest = lazygit_theme_path(app_dir);
    if dest.is_file() {
        return Some(dest);
    }
    let palette = config_reader::load_active_theme(app_dir);
    let input = LazygitThemeInput {
        accent: palette.accent,
        border: palette.border,
        waiting: palette.waiting,
        selection: palette.selection,
        session_selection: palette.session_selection,
        diff_delete: palette.diff_delete,
        is_light: palette.appearance.eq_ignore_ascii_case("light"),
        nerd_font: true,
    };
    write_lazygit_theme_yaml(app_dir, &input).ok()
}

/// Load the base Lazygit theme YAML (with any local `git:` pager block stripped
/// so the remote host only enables `delta` if installed remotely) plus `is_light`.
pub fn load_lazygit_theme_for_remote(app_dir: &Path) -> Option<(String, bool)> {
    let path = ensure_lazygit_theme_file(app_dir)?;
    let raw = fs::read_to_string(path).ok()?;
    let is_light = raw
        .lines()
        .next()
        .is_some_and(|l| l.contains("appearance=light"));
    let base_yaml = match raw.find("\ngit:\n") {
        Some(idx) => format!("{}\n", &raw[..idx]),
        None => raw,
    };
    Some((base_yaml, is_light))
}

/// Build the comma-separated `-ucf` config list for `lazygit`, layering any
/// existing user config(s) BEFORE `overlay_path` so user keybindings remain
/// intact while Gato Desktop's active theme & embedded settings apply cleanly.
pub fn build_lazygit_ucf_arg(
    lg_config_env: Option<&str>,
    default_candidates: &[PathBuf],
    overlay_path: &Path,
) -> Option<String> {
    let overlay_str = overlay_path.to_str()?;
    if overlay_str.is_empty() || overlay_str.contains(',') {
        return None;
    }
    let mut paths: Vec<String> = Vec::new();
    if let Some(env_val) = lg_config_env.map(str::trim).filter(|s| !s.is_empty()) {
        for entry in env_val.split(',').map(str::trim).filter(|s| !s.is_empty()) {
            if entry != overlay_str {
                paths.push(entry.to_string());
            }
        }
    } else if let Some(user_cfg) = default_candidates.iter().find(|p| p.is_file()) {
        let user_str = user_cfg.to_str()?;
        if user_str.contains(',') {
            return None;
        }
        if !user_str.is_empty() && user_str != overlay_str {
            paths.push(user_str.to_string());
        }
    }
    paths.push(overlay_str.to_string());
    Some(paths.join(","))
}

pub fn prepare_local_lazygit_ucf(app_dir: &Path) -> Option<String> {
    let overlay = ensure_lazygit_theme_file(app_dir)?;
    let env_val = std::env::var("LG_CONFIG_FILE").ok();
    let candidates = user_lazygit_config_candidates();
    build_lazygit_ucf_arg(env_val.as_deref(), &candidates, &overlay)
}

// ============================================================================
// Confined Workspace Folder & File Browser (#52 / #56 Section A.3)
// ============================================================================

pub const MAX_SESSION_DIR_ENTRIES: usize = 1000;
pub const MAX_SESSION_FILE_BYTES: usize = 512 * 1024;

/// Strictly validate and normalize a workspace-relative directory/file path.
/// Rejects NUL/control bytes, leading `/` or `~`, backslashes, and `..` segments.
pub fn validate_session_rel_path(raw: Option<&str>, allow_empty: bool) -> Result<String> {
    let trimmed = raw.unwrap_or("").trim();
    if trimmed.is_empty() || trimmed == "." {
        if allow_empty {
            return Ok(String::new());
        }
        bail!("Relative path cannot be empty");
    }
    if trimmed.bytes().any(|b| b == 0 || b < 0x20) {
        bail!("Invalid control characters in path");
    }
    if trimmed.contains('\\') {
        bail!("Backslashes are not allowed in relative workspace paths");
    }
    if trimmed.starts_with('/') || trimmed == "~" || trimmed.starts_with("~/") {
        bail!("Path must be relative to the session workspace");
    }

    let mut clean_parts: Vec<String> = Vec::new();
    for comp in Path::new(trimmed).components() {
        match comp {
            Component::Normal(seg) => {
                let s = seg.to_string_lossy();
                if !s.is_empty() {
                    clean_parts.push(s.into_owned());
                }
            }
            Component::CurDir => {}
            Component::ParentDir | Component::RootDir | Component::Prefix(_) => {
                bail!("Path traversal outside workspace root is not allowed");
            }
        }
    }

    if clean_parts.is_empty() {
        if allow_empty {
            return Ok(String::new());
        }
        bail!("Relative path cannot be empty");
    }
    Ok(clean_parts.join("/"))
}

/// List a single directory inside `root_path` with strict canonicalized
/// confinement, sorted directories-first case-insensitively, capped at 1000 entries.
pub fn list_local_session_dir(
    root_path: &Path,
    rel_path: Option<&str>,
    show_hidden: bool,
) -> Result<SessionDirResponse> {
    let norm_rel = validate_session_rel_path(rel_path, true)?;
    let canonical_root = fs::canonicalize(root_path).with_context(|| {
        format!(
            "Workspace directory does not exist: {}",
            root_path.display()
        )
    })?;
    if !canonical_root.is_dir() {
        bail!(
            "Workspace root is not a directory: {}",
            canonical_root.display()
        );
    }

    let candidate = if norm_rel.is_empty() {
        canonical_root.clone()
    } else {
        canonical_root.join(&norm_rel)
    };
    let canonical_target = fs::canonicalize(&candidate)
        .with_context(|| format!("Directory not found: '{norm_rel}'"))?;
    if !canonical_target.starts_with(&canonical_root) {
        bail!("Access denied: path escapes workspace root");
    }
    if !canonical_target.is_dir() {
        bail!("Path is not a directory: '{norm_rel}'");
    }

    let read_dir = fs::read_dir(&canonical_target)
        .with_context(|| format!("Failed to read directory: '{norm_rel}'"))?;

    let mut entries: Vec<SessionDirEntry> = Vec::new();
    for entry_res in read_dir {
        let Ok(entry) = entry_res else {
            continue;
        };
        let name = entry.file_name().to_string_lossy().into_owned();
        if !show_hidden && name.starts_with('.') {
            continue;
        }
        let entry_path = entry.path();
        let Ok(lmeta) = fs::symlink_metadata(&entry_path) else {
            continue;
        };
        let is_symlink = lmeta.file_type().is_symlink();
        let (is_dir, size, modified_ms) = if is_symlink {
            let resolved = fs::canonicalize(&entry_path).ok();
            let confined_target = resolved.filter(|p| p.starts_with(&canonical_root));
            if let Some(target) = confined_target {
                let tmeta = fs::metadata(&target).ok();
                let dir = tmeta.as_ref().is_some_and(|m| m.is_dir());
                let sz = if dir {
                    None
                } else {
                    tmeta.as_ref().map(|m| m.len())
                };
                let mtime = tmeta
                    .as_ref()
                    .and_then(|m| m.modified().ok())
                    .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
                    .map(|d| d.as_millis() as u64);
                (dir, sz, mtime)
            } else {
                // Dangling or escaping symlink: never advertise as a traversable directory.
                let mtime = lmeta
                    .modified()
                    .ok()
                    .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
                    .map(|d| d.as_millis() as u64);
                (false, None, mtime)
            }
        } else {
            let dir = lmeta.is_dir();
            let sz = if dir { None } else { Some(lmeta.len()) };
            let mtime = lmeta
                .modified()
                .ok()
                .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
                .map(|d| d.as_millis() as u64);
            (dir, sz, mtime)
        };

        let rel_entry = if norm_rel.is_empty() {
            name.clone()
        } else {
            format!("{norm_rel}/{name}")
        };
        entries.push(SessionDirEntry {
            name,
            path: rel_entry,
            is_dir,
            size,
            modified_ms,
            is_symlink: Some(is_symlink),
        });
    }

    entries.sort_by(|a, b| {
        b.is_dir
            .cmp(&a.is_dir)
            .then_with(|| {
                a.name
                    .to_ascii_lowercase()
                    .cmp(&b.name.to_ascii_lowercase())
            })
            .then_with(|| a.name.cmp(&b.name))
    });

    let truncated = entries.len() > MAX_SESSION_DIR_ENTRIES;
    if truncated {
        entries.truncate(MAX_SESSION_DIR_ENTRIES);
    }

    Ok(SessionDirResponse {
        dir: norm_rel,
        entries,
        truncated,
        is_remote: false,
    })
}

/// Convert raw bytes read up to `max_bytes + 1` into a bounded text/binary
/// [`SessionFileContentResponse`].
pub fn decode_bounded_file_bytes(mut raw: Vec<u8>, max_bytes: usize) -> SessionFileContentResponse {
    let truncated = raw.len() > max_bytes;
    if truncated {
        raw.truncate(max_bytes);
    }
    let check_len = raw.len().min(8192);
    let is_binary = raw[..check_len].contains(&0);
    if is_binary {
        return SessionFileContentResponse {
            content: String::new(),
            is_binary: true,
            truncated,
        };
    }
    let content = String::from_utf8_lossy(&raw).into_owned();
    SessionFileContentResponse {
        content,
        is_binary: false,
        truncated,
    }
}

/// Read a single file confined strictly under `root_path`, capped at 512 KiB
/// with NUL-byte binary detection.
pub fn read_local_session_file(
    root_path: &Path,
    req_path: &str,
) -> Result<SessionFileContentResponse> {
    let trimmed = req_path.trim();
    if trimmed.is_empty() {
        bail!("File path cannot be empty");
    }
    if trimmed.bytes().any(|b| b == 0 || b < 0x20) {
        bail!("Invalid control characters in file path");
    }

    let canonical_root = fs::canonicalize(root_path).with_context(|| {
        format!(
            "Workspace directory does not exist: {}",
            root_path.display()
        )
    })?;
    if !canonical_root.is_dir() {
        bail!(
            "Workspace root is not a directory: {}",
            canonical_root.display()
        );
    }

    let candidate = if Path::new(trimmed).is_absolute() {
        PathBuf::from(trimmed)
    } else if trimmed == "~" || trimmed.starts_with("~/") {
        if trimmed == "~" {
            dirs::home_dir().ok_or_else(|| anyhow!("Could not resolve home directory"))?
        } else {
            let rest = trimmed.strip_prefix("~/").unwrap_or("");
            dirs::home_dir()
                .ok_or_else(|| anyhow!("Could not resolve home directory"))?
                .join(rest)
        }
    } else {
        let norm_rel = validate_session_rel_path(Some(trimmed), false)?;
        canonical_root.join(norm_rel)
    };

    let canonical_target =
        fs::canonicalize(&candidate).with_context(|| format!("File not found: '{trimmed}'"))?;
    if !canonical_target.starts_with(&canonical_root) {
        bail!("Access denied: file escapes workspace root");
    }
    let meta = fs::metadata(&canonical_target)
        .with_context(|| format!("Failed to stat file: '{trimmed}'"))?;
    if !meta.is_file() {
        bail!("Path is not a regular file: '{trimmed}'");
    }

    let file = fs::File::open(&canonical_target)
        .with_context(|| format!("Failed to open file: '{trimmed}'"))?;
    let mut raw = Vec::new();
    file.take((MAX_SESSION_FILE_BYTES + 1) as u64)
        .read_to_end(&mut raw)
        .with_context(|| format!("Failed to read file: '{trimmed}'"))?;

    Ok(decode_bounded_file_bytes(raw, MAX_SESSION_FILE_BYTES))
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::TempDir;

    #[test]
    fn detects_actions_from_package_json_cargo_makefile_and_orca_yaml() {
        let dir = TempDir::new().unwrap();
        fs::write(
            dir.path().join("package.json"),
            r#"{"scripts": {"dev": "vite", "test": "vitest", "build": "vite build"}}"#,
        )
        .unwrap();
        fs::write(dir.path().join("pnpm-lock.yaml"), "lockfileVersion: 9").unwrap();
        fs::write(
            dir.path().join("Cargo.toml"),
            "[package]\nname = \"demo\"\n",
        )
        .unwrap();
        fs::write(
            dir.path().join("Makefile"),
            ".PHONY: build\nbuild:\n\techo building\nlint:\n\techo linting\n_internal:\n\techo hidden\n",
        )
        .unwrap();
        fs::write(
            dir.path().join("orca.yaml"),
            "scripts:\n  setup: ./scripts/setup.sh\n",
        )
        .unwrap();

        let actions = detect_project_actions(dir.path().to_str().unwrap());
        let cmds: Vec<&str> = actions.iter().map(|a| a.command.as_str()).collect();
        assert!(cmds.contains(&"pnpm dev"));
        assert!(cmds.contains(&"pnpm test"));
        assert!(cmds.contains(&"cargo check"));
        assert!(cmds.contains(&"make build"));
        assert!(cmds.contains(&"make lint"));
        assert!(!cmds.contains(&"make _internal"));
        assert!(cmds.contains(&"./scripts/setup.sh"));
    }

    #[test]
    fn validates_external_targets_against_option_and_scheme_injection() {
        assert!(validate_external_arg("javascript:alert(1)", true).is_err());
        assert!(validate_external_arg("file:///etc/passwd", true).is_err());
        assert!(validate_external_arg("https://github.com/org/repo/pull/1", true).is_ok());
        assert!(validate_external_arg("-rf", false).is_err());
        assert!(validate_external_arg("/nonexistent/path/xyz123", false).is_err());
    }

    #[test]
    fn expands_tilde_home_paths_for_external_open_and_rejects_invalid_tilde() {
        let home = TempDir::new().unwrap();
        let assets = home.path().join("Code/gato/desktop/assets");
        fs::create_dir_all(&assets).unwrap();
        let icon = assets.join("rico-icon.png");
        fs::write(&icon, b"png").unwrap();

        let expanded_file = validate_external_arg_with_home(
            "~/Code/gato/desktop/assets/rico-icon.png",
            false,
            Some(home.path()),
        )
        .expect("tilde file should expand and validate");
        assert_eq!(expanded_file, icon.to_string_lossy());

        let expanded_home =
            validate_external_arg_with_home("~", false, Some(home.path())).expect("tilde home");
        assert_eq!(expanded_home, home.path().to_string_lossy());

        assert!(validate_external_arg_with_home(
            "~/Code/gato/desktop/assets/missing.png",
            false,
            Some(home.path()),
        )
        .is_err());
        assert!(validate_external_arg_with_home(
            "~otheruser/rico-icon.png",
            false,
            Some(home.path()),
        )
        .is_err());
        assert!(validate_external_arg_with_home(
            "~/Code/gato/desktop/assets/rico-icon.png",
            false,
            None,
        )
        .is_err());
    }

    #[test]
    fn builds_default_and_finder_open_commands_distinctly() {
        #[cfg(target_os = "macos")]
        {
            assert_eq!(
                build_default_or_finder_command_args("/tmp/paper.pdf", "default", true),
                Some(("open", vec!["--".to_string(), "/tmp/paper.pdf".to_string()]))
            );
            assert_eq!(
                build_default_or_finder_command_args("/tmp/paper.pdf", "finder", true),
                Some(("open", vec!["-R".to_string(), "/tmp/paper.pdf".to_string()]))
            );
            assert_eq!(
                build_default_or_finder_command_args("/tmp/dir", "finder", false),
                Some(("open", vec!["--".to_string(), "/tmp/dir".to_string()]))
            );
        }
        #[cfg(target_os = "linux")]
        {
            assert_eq!(
                build_default_or_finder_command_args("/tmp/paper.pdf", "default", true),
                Some(("xdg-open", vec!["/tmp/paper.pdf".to_string()]))
            );
            assert_eq!(
                build_default_or_finder_command_args("/tmp/paper.pdf", "finder", true),
                Some(("xdg-open", vec!["/tmp".to_string()]))
            );
        }
    }

    #[test]
    fn git_quick_status_gracefully_handles_missing_remote_path() {
        let st = get_git_quick_status("~/remote-only-path-that-does-not-exist", None, false);
        assert!(!st.is_git_repo);
        assert_eq!(st.dirty_count, 0);
        assert!(st.pr.is_none());
    }

    #[test]
    fn parses_porcelain_v2_branch_and_dirty_count() {
        let sample = "\
# branch.oid 0123456789abcdef
# branch.head feat/liquid-glass
1 .M N... 100644 100644 100644 abc def src/lib.rs
? untracked.txt
";
        assert_eq!(
            parse_porcelain_v2_status(sample),
            (Some("feat/liquid-glass".to_string()), 2)
        );

        let detached = "# branch.head (detached)\n";
        assert_eq!(
            parse_porcelain_v2_status(detached),
            (Some("HEAD".to_string()), 0)
        );
    }

    #[cfg(unix)]
    #[test]
    fn timeout_runner_drains_large_stdout_without_pipe_deadlock() {
        // Produce >128 KiB stdout (double macOS/Linux 64 KiB pipe buffer) — must NOT deadlock!
        let mut cmd = Command::new("/bin/sh");
        cmd.args([
            "-c",
            "dd if=/dev/zero bs=1024 count=160 2>/dev/null | tr '\\0' 'x'",
        ]);
        let out = run_command_stdout_with_timeout(&mut cmd, Duration::from_secs(3))
            .expect("large output should complete cleanly");
        assert_eq!(out.len(), 160 * 1024);

        // Hanging process must be killed promptly at timeout.
        let mut slow = Command::new("/bin/sh");
        slow.args(["-c", "sleep 5"]);
        let started = Instant::now();
        assert!(run_command_stdout_with_timeout(&mut slow, Duration::from_millis(120)).is_none());
        assert!(started.elapsed() < Duration::from_secs(2));
    }

    #[test]
    fn validates_git_ref_args_and_bounds_project_action_file_reads() {
        assert_eq!(validate_git_ref_arg("main"), Some("main"));
        assert_eq!(
            validate_git_ref_arg("origin/release-1.0"),
            Some("origin/release-1.0")
        );
        assert_eq!(validate_git_ref_arg("--output=/tmp/pwn"), None);
        assert_eq!(validate_git_ref_arg("-n"), None);
        assert_eq!(validate_git_ref_arg("main --exec=sh"), None);
        assert_eq!(validate_git_ref_arg("main\n--flag"), None);
        assert_eq!(validate_git_ref_arg("   "), None);

        let dir = TempDir::new().unwrap();
        // Oversized Makefile (> 512 KiB) must be skipped rather than OOMing.
        let big = format!("build:\n\techo hi\n# {}\n", "x".repeat(600 * 1024));
        fs::write(dir.path().join("Makefile"), big).unwrap();
        assert!(read_bounded_utf8(&dir.path().join("Makefile"), MAX_ACTION_FILE_BYTES).is_none());
        assert!(detect_project_actions_uncached(dir.path()).is_empty());
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn is_bundled_macos_app_is_false_under_cargo_test_without_crashing() {
        assert!(!is_bundled_macos_app());
    }

    #[test]
    fn builds_argv_safe_notification_arguments_for_all_tiers() {
        let icon = Path::new("/tmp/gato-notif-icons/claude.png");

        // Linux `notify-send`
        let linux_args = build_notify_send_args("-weird title", "Ready for review", Some(icon));
        let linux_strs: Vec<String> = linux_args
            .iter()
            .map(|a| a.to_string_lossy().into_owned())
            .collect();
        assert_eq!(
            linux_strs,
            vec![
                "--app-name=Gato",
                "-i",
                "/tmp/gato-notif-icons/claude.png",
                "--",
                "-weird title",
                "Ready for review",
            ]
        );

        // macOS `alerter` (includes `-contentImage`, `-subtitle`, `-timeout`, NO `-sender`)
        let alerter_args = build_macos_helper_args(
            "alerter",
            "Build finished",
            Some("Claude"),
            "-dashed body",
            Some(icon),
        );
        let alerter_strs: Vec<String> = alerter_args
            .iter()
            .map(|a| a.to_string_lossy().into_owned())
            .collect();
        assert_eq!(
            alerter_strs,
            vec![
                "-title",
                "Build finished",
                "-subtitle",
                "Claude",
                "-message",
                " -dashed body",
                "-contentImage",
                "/tmp/gato-notif-icons/claude.png",
                "-timeout",
                "10",
            ]
        );
        assert!(!alerter_strs.iter().any(|a| a == "-sender"));

        // macOS `terminal-notifier` (omits `-timeout` and `-sender`)
        let tn_args = build_macos_helper_args(
            "terminal-notifier",
            "Waiting",
            Some("Antigravity"),
            "Needs approval",
            Some(icon),
        );
        let tn_strs: Vec<String> = tn_args
            .iter()
            .map(|a| a.to_string_lossy().into_owned())
            .collect();
        assert!(!tn_strs.iter().any(|a| a == "-timeout" || a == "-sender"));
        assert!(tn_strs
            .windows(2)
            .any(|w| w == ["-subtitle", "Antigravity"]));
        assert!(tn_strs
            .windows(2)
            .any(|w| w == ["-contentImage", "/tmp/gato-notif-icons/claude.png"]));

        // macOS `osascript` with & without subtitle
        let with_sub = build_osascript_notification_args("Session \"A\"", Some("OpenCode"), "Done");
        assert!(with_sub
            .iter()
            .any(|a| a.contains("subtitle (item 3 of argv)")));
        assert_eq!(
            &with_sub[with_sub.len() - 4..],
            &["--", "Session \"A\"", "Done", "OpenCode"]
        );

        let without_sub = build_osascript_notification_args("System", None, "Daemon started");
        assert!(!without_sub.iter().any(|a| a.contains("subtitle")));
        assert_eq!(
            &without_sub[without_sub.len() - 3..],
            &["--", "System", "Daemon started"]
        );

        // Subtitle sanitization
        assert_eq!(
            sanitize_notification_subtitle(Some("agy")),
            Some("Antigravity".to_string())
        );
        assert_eq!(
            sanitize_notification_subtitle(Some("github-copilot")),
            Some("Copilot".to_string())
        );
        assert_eq!(sanitize_notification_subtitle(Some("   ")), None);
        assert_eq!(sanitize_notification_subtitle(None), None);
    }

    #[test]
    fn validates_repo_relative_paths_and_parses_gh_run_ids() {
        assert_eq!(
            validate_repo_relative_path("src/lib.rs").unwrap(),
            "src/lib.rs"
        );
        assert!(validate_repo_relative_path("../secret").is_err());
        assert!(validate_repo_relative_path("/etc/passwd").is_err());
        assert!(validate_repo_relative_path("  ").is_err());

        assert_eq!(
            parse_github_run_id_from_url(
                "https://github.com/org/repo/actions/runs/9876543210/job/12345"
            ),
            Some(9876543210)
        );
        assert_eq!(
            parse_github_run_id_from_url("https://github.com/org/repo/pull/42"),
            None
        );
    }

    #[test]
    fn builds_settings_patch_json_and_updates_local_config_toml() {
        let patch =
            build_settings_patch_json("session.prevent_sleep_when_active", serde_json::json!(true))
                .unwrap();
        assert_eq!(
            patch,
            serde_json::json!({ "session": { "prevent_sleep_when_active": true } })
        );
        assert!(build_settings_patch_json("", serde_json::json!(1)).is_err());
        assert!(build_settings_patch_json("a..b", serde_json::json!(1)).is_err());

        let app_dir = TempDir::new().unwrap();
        assert!(!read_local_prevent_sleep(app_dir.path()));
        update_local_config_toml_setting(
            app_dir.path(),
            "session.prevent_sleep_when_active",
            &serde_json::json!(true),
        )
        .unwrap();
        assert!(read_local_prevent_sleep(app_dir.path()));
    }

    #[test]
    fn discovers_local_sounds_and_blocks_path_traversal() {
        let app_dir = TempDir::new().unwrap();
        let sounds_dir = app_dir.path().join("sounds");
        fs::create_dir_all(&sounds_dir).unwrap();
        fs::write(sounds_dir.join("wololo.wav"), b"RIFF").unwrap();
        fs::write(sounds_dir.join("rogan.ogg"), b"OggS").unwrap();
        fs::write(app_dir.path().join("outside.wav"), b"RIFF").unwrap();

        let listed = list_notification_sounds_local(app_dir.path());
        assert_eq!(listed.sounds, vec!["rogan.ogg", "wololo.wav"]);
        assert_eq!(listed.selected, "rogan.ogg");

        assert_eq!(
            resolve_sound_file_path(app_dir.path(), Some("wololo.wav")),
            Some(sounds_dir.join("wololo.wav"))
        );
        assert_eq!(
            resolve_sound_file_path(app_dir.path(), Some("wololo")),
            Some(sounds_dir.join("wololo.wav"))
        );
        assert_eq!(
            resolve_sound_file_path(app_dir.path(), Some("../outside.wav")),
            None
        );
        assert_eq!(
            resolve_sound_file_path(app_dir.path(), Some("/etc/passwd")),
            None
        );
    }

    #[test]
    fn local_git_stage_unstage_discard_commit_and_checkpoints_work_end_to_end() {
        let tmp = TempDir::new().unwrap();
        let repo = tmp.path().join("repo");
        let app_dir = tmp.path().join("app");
        fs::create_dir_all(&repo).unwrap();
        fs::create_dir_all(&app_dir).unwrap();

        assert!(run_git_full(&repo, &["init"], None, &[]).unwrap().success);
        assert!(
            run_git_full(
                &repo,
                &["config", "user.email", "gato@example.com"],
                None,
                &[]
            )
            .unwrap()
            .success
        );
        assert!(
            run_git_full(&repo, &["config", "user.name", "Gato Test"], None, &[])
                .unwrap()
                .success
        );

        fs::write(repo.join("a.txt"), "v1\n").unwrap();
        git_stage_local(&repo, Some("a.txt"), None, false).unwrap();
        let commit1 = git_commit_local(&repo, "initial commit", false).unwrap();
        assert!(!commit1.sha.is_empty());
        assert_eq!(commit1.summary, "initial commit");

        // Edit tracked file + stage + unstage + discard
        fs::write(repo.join("a.txt"), "v2-dirty\n").unwrap();
        git_stage_local(&repo, Some("a.txt"), None, false).unwrap();
        git_unstage_local(&repo, Some("a.txt"), None, false).unwrap();
        git_discard_local(&repo, "a.txt", None).unwrap();
        assert_eq!(fs::read_to_string(repo.join("a.txt")).unwrap(), "v1\n");

        // Create checkpoint with dirty change, then mutate & add extra file, then restore!
        fs::write(repo.join("a.txt"), "checkpoint-state\n").unwrap();
        let created =
            create_workspace_checkpoint_local(&app_dir, "sess-1", &repo, Some("before turn"))
                .unwrap();
        assert_eq!(created.checkpoint.label, "before turn");
        assert_eq!(created.checkpoint.dirty_files, 1);

        // Verify real git index is still clean (staged nothing).
        let cached = run_git_full(&repo, &["diff", "--cached", "--name-only"], None, &[]).unwrap();
        assert!(cached.stdout.trim().is_empty());

        fs::write(repo.join("a.txt"), "after-turn-edit\n").unwrap();
        fs::write(repo.join("extra.txt"), "new file\n").unwrap();

        let restored =
            restore_workspace_checkpoint_local(&app_dir, "sess-1", &repo, &created.checkpoint.id)
                .unwrap();
        assert!(restored.ok);
        assert!(restored.restored_files >= 1);
        assert_eq!(
            fs::read_to_string(repo.join("a.txt")).unwrap(),
            "checkpoint-state\n"
        );
        assert!(!repo.join("extra.txt").exists());

        let conflicts = git_get_conflicts_local(&repo).unwrap();
        assert!(conflicts.files.is_empty());
    }

    #[test]
    fn lazygit_theme_yaml_renders_required_keys_sanitizes_colors_and_layers_ucf() {
        let input = LazygitThemeInput {
            accent: "#7e9cd8".into(),
            border: "#54546d".into(),
            waiting: "#dca561".into(),
            selection: "#2d4f67".into(),
            session_selection: "#2a2a37".into(),
            diff_delete: "invalid; injection\n".into(),
            is_light: false,
            nerd_font: true,
        };
        let dark_yaml = render_lazygit_theme_yaml(&input, true);
        assert!(dark_yaml.starts_with("# gato-lazygit-theme appearance=dark\n"));
        assert!(dark_yaml.contains("border: rounded"));
        assert!(dark_yaml.contains("mouseEvents: true"));
        assert!(dark_yaml.contains("showRandomTip: false"));
        assert!(dark_yaml.contains("showCommandLog: false"));
        assert!(dark_yaml.contains("splitDiff: auto"));
        assert!(dark_yaml.contains("portraitMode: auto"));
        assert!(dark_yaml.contains("nerdFontsVersion: \"3\""));
        assert!(dark_yaml.contains("quitOnTopLevelReturn: false"));
        assert!(dark_yaml.contains("confirmOnQuit: false"));
        assert!(dark_yaml.contains("activeBorderColor:\n      - \"#7e9cd8\"\n      - bold"));
        assert!(dark_yaml.contains("inactiveBorderColor:\n      - \"#54546d\""));
        assert!(
            dark_yaml.contains("searchingActiveBorderColor:\n      - \"#dca561\"\n      - bold")
        );
        assert!(dark_yaml.contains("optionsTextColor:\n      - \"#7e9cd8\""));
        assert!(dark_yaml.contains("selectedLineBgColor:\n      - \"#2d4f67\""));
        assert!(dark_yaml.contains("inactiveViewSelectedLineBgColor:\n      - \"#2a2a37\""));
        // Invalid diff_delete fell back cleanly without YAML injection
        assert!(dark_yaml.contains("unstagedChangesColor:\n      - \"#c34043\""));
        assert!(!dark_yaml.contains("injection"));
        assert!(dark_yaml.contains("markedBaseCommitBgColor:\n      - \"#dca561\""));
        assert!(dark_yaml.contains("cherryPickedCommitFgColor:\n      - \"#7e9cd8\""));
        assert!(dark_yaml.contains("defaultFgColor:\n      - default"));
        assert!(dark_yaml.contains("pager: delta --dark --paging=never"));

        let light_input = LazygitThemeInput {
            is_light: true,
            nerd_font: false,
            ..input.clone()
        };
        let light_yaml = render_lazygit_theme_yaml(&light_input, true);
        assert!(light_yaml.contains("appearance=light"));
        assert!(light_yaml.contains("nerdFontsVersion: \"\""));
        assert!(light_yaml.contains("pager: delta --light --paging=never"));

        let no_delta_yaml = render_lazygit_theme_yaml(&light_input, false);
        assert!(!no_delta_yaml.contains("delta"));

        // Atomic write & remote load strips local delta pager while preserving appearance.
        let tmp = TempDir::new().unwrap();
        let written = write_lazygit_theme_yaml(tmp.path(), &light_input).unwrap();
        assert_eq!(written, lazygit_theme_path(tmp.path()));
        assert!(written.is_file());
        let (remote_yaml, is_light) = load_lazygit_theme_for_remote(tmp.path()).unwrap();
        assert!(is_light);
        assert!(!remote_yaml.contains("pagers:"));
        assert!(remote_yaml.contains("border: rounded"));

        // `-ucf` layering places existing user config BEFORE Gato's overlay.
        let user_cfg = tmp.path().join("user-config.yml");
        fs::write(&user_cfg, "gui:\n  language: en\n").unwrap();
        let ucf = build_lazygit_ucf_arg(None, std::slice::from_ref(&user_cfg), &written).unwrap();
        assert_eq!(ucf, format!("{},{}", user_cfg.display(), written.display()));
    }

    #[test]
    fn list_local_session_dir_sorts_filters_hidden_and_rejects_traversal() {
        let tmp = TempDir::new().unwrap();
        let ws = tmp.path().join("workspace");
        let outside = tmp.path().join("outside");
        fs::create_dir_all(ws.join("src/components")).unwrap();
        fs::create_dir_all(ws.join("alpha")).unwrap();
        fs::create_dir_all(ws.join(".git")).unwrap();
        fs::create_dir_all(&outside).unwrap();
        fs::write(ws.join("README.md"), "# hello\n").unwrap();
        fs::write(ws.join("Cargo.toml"), "[package]\n").unwrap();
        fs::write(ws.join(".env"), "SECRET=1\n").unwrap();
        fs::write(ws.join("src/components/App.tsx"), "export {};\n").unwrap();
        fs::write(outside.join("secret.txt"), "top-secret\n").unwrap();

        #[cfg(unix)]
        {
            std::os::unix::fs::symlink(&outside, ws.join("escape_link")).unwrap();
            std::os::unix::fs::symlink(ws.join("alpha"), ws.join("inside_link")).unwrap();
        }

        // Root listing (show_hidden = false): dirs first, alphabetical case-insensitive, dotfiles hidden.
        let root = list_local_session_dir(&ws, None, false).unwrap();
        assert_eq!(root.dir, "");
        assert!(!root.is_remote);
        assert!(!root.truncated);
        let names: Vec<&str> = root.entries.iter().map(|e| e.name.as_str()).collect();
        assert!(!names.contains(&".git"));
        assert!(!names.contains(&".env"));
        assert_eq!(names[0], "alpha");
        // Subdirectory `src` comes before files
        let src_pos = names.iter().position(|n| *n == "src").unwrap();
        let cargo_pos = names.iter().position(|n| *n == "Cargo.toml").unwrap();
        let readme_pos = names.iter().position(|n| *n == "README.md").unwrap();
        assert!(src_pos < cargo_pos);
        assert!(cargo_pos < readme_pos);

        // Escaping symlink must NOT be advertised as a directory and MUST fail traversal!
        #[cfg(unix)]
        {
            let esc = root
                .entries
                .iter()
                .find(|e| e.name == "escape_link")
                .expect("escape_link listed");
            assert!(!esc.is_dir);
            assert_eq!(esc.is_symlink, Some(true));
            assert!(list_local_session_dir(&ws, Some("escape_link"), false).is_err());

            let inside = root
                .entries
                .iter()
                .find(|e| e.name == "inside_link")
                .expect("inside_link listed");
            assert!(inside.is_dir);
            assert_eq!(inside.is_symlink, Some(true));
        }

        // Hidden entries revealed when `show_hidden = true`.
        let with_hidden = list_local_session_dir(&ws, None, true).unwrap();
        assert!(with_hidden
            .entries
            .iter()
            .any(|e| e.name == ".git" && e.is_dir));
        assert!(with_hidden
            .entries
            .iter()
            .any(|e| e.name == ".env" && !e.is_dir));

        // Subfolder listing preserves normalized relative paths.
        let sub = list_local_session_dir(&ws, Some("src/components"), false).unwrap();
        assert_eq!(sub.dir, "src/components");
        assert_eq!(sub.entries.len(), 1);
        assert_eq!(sub.entries[0].name, "App.tsx");
        assert_eq!(sub.entries[0].path, "src/components/App.tsx");
        assert!(!sub.entries[0].is_dir);
        assert_eq!(sub.entries[0].size, Some(11));

        // Traversal & absolute path attempts must be rejected.
        assert!(list_local_session_dir(&ws, Some(".."), false).is_err());
        assert!(list_local_session_dir(&ws, Some("src/../../outside"), false).is_err());
        assert!(list_local_session_dir(&ws, Some("/etc"), false).is_err());
        assert!(list_local_session_dir(&ws, Some("~/Desktop"), false).is_err());
        assert!(list_local_session_dir(&ws, Some("src\0bad"), false).is_err());

        // Local file reader: confinement, binary detection, and 512 KiB truncation.
        let ok_file = read_local_session_file(&ws, "src/components/App.tsx").unwrap();
        assert_eq!(ok_file.content, "export {};\n");
        assert!(!ok_file.is_binary);
        assert!(!ok_file.truncated);

        assert!(read_local_session_file(&ws, "../outside/secret.txt").is_err());
        assert!(
            read_local_session_file(&ws, outside.join("secret.txt").to_str().unwrap()).is_err()
        );
        #[cfg(unix)]
        assert!(read_local_session_file(&ws, "escape_link/secret.txt").is_err());

        fs::write(ws.join("bin.dat"), b"\x00\x01\x02hello").unwrap();
        let bin_res = read_local_session_file(&ws, "bin.dat").unwrap();
        assert!(bin_res.is_binary);
        assert!(bin_res.content.is_empty());

        let big = vec![b'x'; MAX_SESSION_FILE_BYTES + 128];
        fs::write(ws.join("big.txt"), &big).unwrap();
        let big_res = read_local_session_file(&ws, "big.txt").unwrap();
        assert!(!big_res.is_binary);
        assert!(big_res.truncated);
        assert_eq!(big_res.content.len(), MAX_SESSION_FILE_BYTES);
    }
}
