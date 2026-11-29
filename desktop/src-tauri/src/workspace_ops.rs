//! Cross-platform workspace & OS utility operations (macOS + Linux):
//! - `open_external`: Finder/Files, Terminal, Cursor, VS Code, Zed, Browser
//! - `get_git_quick_status`: fast non-locking git stats + optional short-timeout `gh pr view`
//! - `detect_project_actions`: auto-detects runnable commands from package.json, Cargo.toml, Makefile, orca.yaml, .agent-of-empires/config.toml
//! - `send_native_notification`: argv-safe OS notifications with AI agent brand icons (macOS `UNUserNotificationCenter` / `alerter` / `terminal-notifier` / `osascript`; Linux `notify-send`)

use std::collections::{HashMap, HashSet};
use std::fs;
use std::io::Read;
use std::path::Path;
use std::process::{Command, Stdio};
use std::sync::{Mutex, OnceLock, RwLock};
use std::time::{Duration, Instant};

use anyhow::{bail, Context, Result};
use serde::{Deserialize, Serialize};

use crate::env_path;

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
}
