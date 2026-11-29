//! Cross-platform workspace & OS utility operations (macOS + Linux):
//! - `open_external`: Finder/Files, Terminal, Cursor, VS Code, Zed, Browser
//! - `get_git_quick_status`: fast non-locking git stats + optional short-timeout `gh pr view`
//! - `detect_project_actions`: auto-detects runnable commands from package.json, Cargo.toml, Makefile, orca.yaml, .agent-of-empires/config.toml
//! - `send_native_notification`: argv-safe OS notifications (macOS `osascript` / Linux `notify-send`)

use std::collections::{HashMap, HashSet};
use std::fs;
use std::io::Read;
use std::path::Path;
use std::process::{Command, Stdio};
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant};

use anyhow::{bail, Context, Result};
use serde::{Deserialize, Serialize};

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

fn validate_external_arg(raw: &str, is_url: bool) -> Result<String> {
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
    } else {
        if trimmed.starts_with('-') {
            bail!("Path cannot start with '-'");
        }
        if !Path::new(trimmed).exists() {
            bail!("Path does not exist locally: {trimmed}");
        }
    }
    Ok(trimmed.to_string())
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
    if let Ok(path_var) = std::env::var("PATH") {
        for dir in std::env::split_paths(&path_var) {
            if dir.join(name).is_file() {
                return true;
            }
        }
    }
    false
}

fn has_gh_binary() -> bool {
    static HAS_GH: OnceLock<bool> = OnceLock::new();
    *HAS_GH.get_or_init(|| binary_in_path("gh"))
}

pub fn open_external(path_or_url: &str, target: &str) -> Result<()> {
    let normalized = target.trim().to_ascii_lowercase();
    let is_browser = normalized == "browser";
    let arg = validate_external_arg(path_or_url, is_browser)?;

    #[cfg(target_os = "macos")]
    {
        match normalized.as_str() {
            "browser" => spawn_detached(Command::new("open").args(["--", &arg])),
            "finder" => {
                let p = Path::new(&arg);
                if p.is_file() {
                    spawn_detached(Command::new("open").args(["-R", &arg]))
                } else {
                    spawn_detached(Command::new("open").args(["--", &arg]))
                }
            }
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
                if binary_in_path("cursor") {
                    spawn_detached(Command::new("cursor").args(["--", &arg]))
                } else {
                    spawn_detached(Command::new("open").args(["-a", "Cursor", "--", &arg]))
                }
            }
            "vscode" => {
                if binary_in_path("code") {
                    spawn_detached(Command::new("code").args(["--", &arg]))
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
                if binary_in_path("zed") {
                    spawn_detached(Command::new("zed").args(["--", &arg]))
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
            "browser" => spawn_detached(Command::new("xdg-open").arg(&arg)),
            "finder" => {
                let dir = if Path::new(&arg).is_file() {
                    Path::new(&arg)
                        .parent()
                        .map(|p| p.to_string_lossy().into_owned())
                        .unwrap_or_else(|| arg.clone())
                } else {
                    arg
                };
                spawn_detached(Command::new("xdg-open").arg(&dir))
            }
            "terminal" => {
                let dir = if Path::new(&arg).is_file() {
                    Path::new(&arg)
                        .parent()
                        .map(|p| p.to_string_lossy().into_owned())
                        .unwrap_or_else(|| arg.clone())
                } else {
                    arg
                };
                if binary_in_path("ghostty") {
                    spawn_detached(
                        Command::new("ghostty").arg(format!("--working-directory={dir}")),
                    )
                } else if binary_in_path("kitty") {
                    spawn_detached(Command::new("kitty").args(["--directory", &dir]))
                } else if binary_in_path("alacritty") {
                    spawn_detached(Command::new("alacritty").args(["--working-directory", &dir]))
                } else if binary_in_path("gnome-terminal") {
                    spawn_detached(
                        Command::new("gnome-terminal").arg(format!("--working-directory={dir}")),
                    )
                } else if binary_in_path("konsole") {
                    spawn_detached(Command::new("konsole").args(["--workdir", &dir]))
                } else {
                    spawn_detached(Command::new("x-terminal-emulator").current_dir(&dir))
                }
            }
            "cursor" => spawn_detached(Command::new("cursor").args(["--", &arg])),
            "vscode" => spawn_detached(Command::new("code").args(["--", &arg])),
            "zed" => spawn_detached(Command::new("zed").args(["--", &arg])),
            other => bail!("Unsupported external target: '{other}'"),
        }
    }

    #[cfg(not(any(target_os = "macos", target_os = "linux")))]
    {
        let _ = arg;
        bail!("open_external is supported on macOS and Linux");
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
    let mut cmd = Command::new("git");
    cmd.arg("--no-optional-locks")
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
    if !has_gh_binary() {
        return None;
    }
    let mut cmd = Command::new("gh");
    cmd.current_dir(repo).args([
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
// 4. Argv-Safe Native OS Notifications
// ============================================================================

pub fn send_native_notification(title: &str, body: &str) -> Result<()> {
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
        // Pass title & body via `argv` to AppleScript — zero string interpolation,
        // mathematically immune to quoting / shell injection.
        spawn_detached(Command::new("osascript").args([
            "-e",
            "on run argv",
            "-e",
            "display notification (item 2 of argv) with title (item 1 of argv)",
            "-e",
            "end run",
            "--",
            &clean_title,
            &clean_body,
        ]))
    }

    #[cfg(target_os = "linux")]
    {
        if binary_in_path("notify-send") {
            spawn_detached(Command::new("notify-send").args([
                "--app-name=Gato",
                "--",
                &clean_title,
                &clean_body,
            ]))
        } else {
            Ok(())
        }
    }

    #[cfg(not(any(target_os = "macos", target_os = "linux")))]
    {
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
}
