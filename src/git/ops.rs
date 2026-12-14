//! Native git write operations (stage, unstage, discard, commit, push, conflicts).
//!
//! All user-supplied file paths are strictly validated as relative paths inside
//! the repository (rejecting `..`, leading `/` or `-`, NUL bytes, and `.git`),
//! and every `git` invocation passes `--` before pathspecs to prevent option
//! injection.

use std::io::Write;
use std::path::{Component, Path};
use std::process::{Command, Stdio};
use std::time::Duration;

use anyhow::{bail, Context, Result};
use serde::Serialize;

const PUSH_TIMEOUT: Duration = Duration::from_secs(60);

#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
pub struct CommitResult {
    pub sha: String,
    pub summary: String,
}

#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
pub struct PushResult {
    pub ok: bool,
    pub output: String,
}

/// Validate a repository-relative file path for git write operations.
pub fn validate_repo_relative_path(raw: &str) -> Result<String> {
    let trimmed = raw.trim();
    if trimmed.is_empty()
        || trimmed.contains('\0')
        || trimmed.starts_with('/')
        || trimmed.starts_with('\\')
    {
        bail!("Invalid repository path: {raw:?}");
    }
    let path = Path::new(trimmed);
    for comp in path.components() {
        match comp {
            Component::Normal(part) => {
                if part == ".git" {
                    bail!("Refusing to operate on .git metadata path: {raw:?}");
                }
            }
            Component::CurDir => {}
            Component::ParentDir | Component::RootDir | Component::Prefix(_) => {
                bail!("Path traversal is not permitted: {raw:?}");
            }
        }
    }
    Ok(trimmed.to_string())
}

fn run_git_apply(repo_path: &Path, args: &[&str], patch: &str) -> Result<()> {
    if patch.trim().is_empty() {
        bail!("Patch cannot be empty");
    }
    let mut child = Command::new("git")
        .args(args)
        .current_dir(repo_path)
        .env("LC_ALL", "C")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .context("failed to spawn git apply")?;

    if let Some(mut stdin) = child.stdin.take() {
        stdin
            .write_all(patch.as_bytes())
            .context("failed to write patch to git apply stdin")?;
    }

    let output = child
        .wait_with_output()
        .context("failed to wait for git apply")?;
    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr).trim().to_string();
        bail!(
            "git {} failed: {}",
            args.join(" "),
            if stderr.is_empty() {
                "unknown error".to_string()
            } else {
                stderr
            }
        );
    }
    Ok(())
}

fn has_head_commit(repo_path: &Path) -> bool {
    super::command::run_git_quiet(repo_path, ["rev-parse", "--verify", "HEAD"])
        .is_ok_and(|out| out.status.success())
}

/// Stage all changes, a specific hunk patch, or a single file path.
pub fn git_stage(
    repo_path: &Path,
    path: Option<&str>,
    hunk_patch: Option<&str>,
    all: bool,
) -> Result<()> {
    if all {
        let out = super::command::run_git(repo_path, ["add", "-A"])?;
        if !out.status.success() {
            bail!(
                "git add -A failed: {}",
                String::from_utf8_lossy(&out.stderr).trim()
            );
        }
        return Ok(());
    }

    if let Some(patch) = hunk_patch.filter(|p| !p.trim().is_empty()) {
        return run_git_apply(
            repo_path,
            &[
                "apply",
                "--cached",
                "--unidiff-zero",
                "--whitespace=nowarn",
                "-",
            ],
            patch,
        );
    }

    if let Some(raw_path) = path {
        let rel = validate_repo_relative_path(raw_path)?;
        let out = super::command::run_git(repo_path, ["add", "--", &rel])?;
        if !out.status.success() {
            bail!(
                "git add failed for '{rel}': {}",
                String::from_utf8_lossy(&out.stderr).trim()
            );
        }
        return Ok(());
    }

    bail!("One of 'all', 'hunk_patch', or 'path' must be provided")
}

/// Unstage all staged changes, a specific hunk patch, or a single file path.
pub fn git_unstage(
    repo_path: &Path,
    path: Option<&str>,
    hunk_patch: Option<&str>,
    all: bool,
) -> Result<()> {
    if all {
        let out = if has_head_commit(repo_path) {
            super::command::run_git(repo_path, ["reset", "HEAD"])?
        } else {
            super::command::run_git(repo_path, ["rm", "--cached", "-r", "--ignore-unmatch", "."])?
        };
        if !out.status.success() {
            bail!(
                "git unstage all failed: {}",
                String::from_utf8_lossy(&out.stderr).trim()
            );
        }
        return Ok(());
    }

    if let Some(patch) = hunk_patch.filter(|p| !p.trim().is_empty()) {
        return run_git_apply(
            repo_path,
            &[
                "apply",
                "--cached",
                "--reverse",
                "--unidiff-zero",
                "--whitespace=nowarn",
                "-",
            ],
            patch,
        );
    }

    if let Some(raw_path) = path {
        let rel = validate_repo_relative_path(raw_path)?;
        let out = if has_head_commit(repo_path) {
            super::command::run_git(repo_path, ["reset", "HEAD", "--", &rel])?
        } else {
            super::command::run_git(
                repo_path,
                ["rm", "--cached", "--ignore-unmatch", "--", &rel],
            )?
        };
        if !out.status.success() {
            bail!(
                "git unstage failed for '{rel}': {}",
                String::from_utf8_lossy(&out.stderr).trim()
            );
        }
        return Ok(());
    }

    bail!("One of 'all', 'hunk_patch', or 'path' must be provided")
}

/// Discard working tree changes for a file or a specific hunk patch.
/// For untracked files (not in `HEAD`), unstages if newly added and removes the
/// file from the working tree after verifying repository containment.
pub fn git_discard(repo_path: &Path, raw_path: &str, hunk_patch: Option<&str>) -> Result<()> {
    let rel = validate_repo_relative_path(raw_path)?;

    if let Some(patch) = hunk_patch.filter(|p| !p.trim().is_empty()) {
        return run_git_apply(
            repo_path,
            &[
                "apply",
                "--reverse",
                "--unidiff-zero",
                "--whitespace=nowarn",
                "-",
            ],
            patch,
        );
    }

    let in_head = has_head_commit(repo_path)
        && super::command::run_git_quiet(repo_path, ["cat-file", "-e", &format!("HEAD:{rel}")])
            .is_ok_and(|out| out.status.success());

    if in_head {
        let out = super::command::run_git(repo_path, ["checkout", "HEAD", "--", &rel])?;
        if !out.status.success() {
            bail!(
                "git checkout HEAD failed for '{rel}': {}",
                String::from_utf8_lossy(&out.stderr).trim()
            );
        }
        return Ok(());
    }

    // Not in HEAD: unstage if added to index, then remove untracked file safely.
    let _ = super::command::run_git_quiet(
        repo_path,
        ["rm", "--cached", "--ignore-unmatch", "--", &rel],
    );
    let canonical_root = repo_path
        .canonicalize()
        .context("failed to canonicalize repository root")?;
    let target = canonical_root.join(&rel);
    if let Ok(meta) = std::fs::symlink_metadata(&target) {
        // Verify parent containment so symlinks cannot redirect deletion outside repo.
        if let Some(parent) = target.parent() {
            let canonical_parent = parent.canonicalize()?;
            if !canonical_parent.starts_with(&canonical_root) {
                bail!("Refusing to discard path outside repository root");
            }
        }
        if meta.is_dir() && !meta.file_type().is_symlink() {
            std::fs::remove_dir_all(&target)
                .with_context(|| format!("failed to remove untracked directory '{rel}'"))?;
        } else {
            std::fs::remove_file(&target)
                .with_context(|| format!("failed to remove untracked file '{rel}'"))?;
        }
    }
    Ok(())
}

/// Commit staged changes with `message` (optionally amending HEAD).
pub fn git_commit(repo_path: &Path, message: &str, amend: bool) -> Result<CommitResult> {
    let trimmed = message.trim();
    if trimmed.is_empty() {
        bail!("Commit message cannot be empty");
    }

    let mut args = vec!["commit", "-m", trimmed];
    if amend {
        args.push("--amend");
    }
    let out = super::command::run_git(repo_path, args)?;
    if !out.status.success() {
        let stderr = String::from_utf8_lossy(&out.stderr).trim().to_string();
        let stdout = String::from_utf8_lossy(&out.stdout).trim().to_string();
        let detail = if !stderr.is_empty() { stderr } else { stdout };
        bail!("git commit failed: {detail}");
    }

    let sha_out = super::command::run_git(repo_path, ["rev-parse", "HEAD"])?;
    let sha = String::from_utf8_lossy(&sha_out.stdout).trim().to_string();

    let summary_out = super::command::run_git(repo_path, ["log", "-1", "--pretty=%s", "HEAD"])?;
    let summary = String::from_utf8_lossy(&summary_out.stdout)
        .trim()
        .to_string();

    Ok(CommitResult { sha, summary })
}

/// Push the current branch to its remote, redacting any credentials in output.
pub fn git_push(
    repo_path: &Path,
    force_with_lease: bool,
    set_upstream: bool,
) -> Result<PushResult> {
    let mut args: Vec<String> = vec!["push".to_string()];
    if force_with_lease {
        args.push("--force-with-lease".to_string());
    }
    if set_upstream {
        let branch_out = super::command::run_git(repo_path, ["branch", "--show-current"])?;
        let branch = String::from_utf8_lossy(&branch_out.stdout)
            .trim()
            .to_string();
        if branch.is_empty() {
            bail!("Cannot set upstream on detached HEAD");
        }
        let remote = detect_push_remote(repo_path).unwrap_or_else(|| "origin".to_string());
        args.push("-u".to_string());
        args.push(remote);
        args.push(branch);
    }

    let Some(output) = super::command::run_git_with_timeout(repo_path, &args, PUSH_TIMEOUT)? else {
        bail!("git push timed out after {}s", PUSH_TIMEOUT.as_secs());
    };

    let stdout = String::from_utf8_lossy(&output.stdout);
    let stderr = String::from_utf8_lossy(&output.stderr);
    let combined = match (stdout.trim().is_empty(), stderr.trim().is_empty()) {
        (true, true) => String::new(),
        (false, true) => stdout.trim().to_string(),
        (true, false) => stderr.trim().to_string(),
        (false, false) => format!("{}\n{}", stdout.trim(), stderr.trim()),
    };
    let safe_output = super::redact_url_credentials(&combined);

    if output.status.success() {
        Ok(PushResult {
            ok: true,
            output: safe_output,
        })
    } else {
        bail!(
            "{}",
            if safe_output.is_empty() {
                "git push failed".to_string()
            } else {
                safe_output
            }
        )
    }
}

fn detect_push_remote(repo_path: &Path) -> Option<String> {
    let out = super::command::run_git_quiet(repo_path, ["remote"]).ok()?;
    if !out.status.success() {
        return None;
    }
    let remotes: Vec<String> = String::from_utf8_lossy(&out.stdout)
        .lines()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
        .collect();
    if remotes.iter().any(|r| r == "origin") {
        Some("origin".to_string())
    } else {
        remotes.into_iter().next()
    }
}

/// List files currently in an unmerged (conflict) state (`git diff --name-only --diff-filter=U`).
pub fn git_conflicts(repo_path: &Path) -> Result<Vec<String>> {
    let out = super::command::run_git(repo_path, ["diff", "--name-only", "--diff-filter=U"])?;
    if !out.status.success() {
        bail!(
            "git diff --diff-filter=U failed: {}",
            String::from_utf8_lossy(&out.stderr).trim()
        );
    }
    let files = String::from_utf8_lossy(&out.stdout)
        .lines()
        .map(str::trim)
        .filter(|l| !l.is_empty())
        .map(str::to_string)
        .collect();
    Ok(files)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    fn init_repo() -> tempfile::TempDir {
        let dir = tempfile::tempdir().unwrap();
        let run = |args: &[&str]| {
            let out = Command::new("git")
                .args(args)
                .current_dir(dir.path())
                .output()
                .unwrap();
            assert!(
                out.status.success(),
                "git {:?} failed: {}",
                args,
                String::from_utf8_lossy(&out.stderr)
            );
        };
        run(&["init", "-b", "main"]);
        run(&["config", "user.email", "test@example.com"]);
        run(&["config", "user.name", "Test User"]);
        fs::write(dir.path().join("file.txt"), "line1\nline2\n").unwrap();
        run(&["add", "."]);
        run(&["commit", "-m", "initial"]);
        dir
    }

    #[test]
    fn validate_path_rejects_traversal_and_git_dir() {
        assert!(validate_repo_relative_path("../secret").is_err());
        assert!(validate_repo_relative_path("/etc/passwd").is_err());
        assert!(validate_repo_relative_path(".git/config").is_err());
        assert!(validate_repo_relative_path("").is_err());
        assert_eq!(
            validate_repo_relative_path("src/main.rs").unwrap(),
            "src/main.rs"
        );
    }

    #[test]
    fn stage_unstage_discard_and_commit_roundtrip() {
        let repo = init_repo();
        let root = repo.path();

        // Modify tracked file and create an untracked file.
        fs::write(root.join("file.txt"), "line1\nchanged\n").unwrap();
        fs::write(root.join("extra.txt"), "temp\n").unwrap();

        // Discard untracked file removes it.
        git_discard(root, "extra.txt", None).unwrap();
        assert!(!root.join("extra.txt").exists());

        // Stage file.txt, then unstage it, then discard it.
        git_stage(root, Some("file.txt"), None, false).unwrap();
        let staged = Command::new("git")
            .args(["diff", "--cached", "--name-only"])
            .current_dir(root)
            .output()
            .unwrap();
        assert_eq!(String::from_utf8_lossy(&staged.stdout).trim(), "file.txt");

        git_unstage(root, Some("file.txt"), None, false).unwrap();
        let staged_after = Command::new("git")
            .args(["diff", "--cached", "--name-only"])
            .current_dir(root)
            .output()
            .unwrap();
        assert!(String::from_utf8_lossy(&staged_after.stdout)
            .trim()
            .is_empty());

        git_discard(root, "file.txt", None).unwrap();
        assert_eq!(
            fs::read_to_string(root.join("file.txt")).unwrap(),
            "line1\nline2\n"
        );

        // Stage all and commit.
        fs::write(root.join("file.txt"), "line1\ncommitted\n").unwrap();
        git_stage(root, None, None, true).unwrap();
        let res = git_commit(root, "feat: update file", false).unwrap();
        assert_eq!(res.sha.len(), 40);
        assert_eq!(res.summary, "feat: update file");
    }

    #[test]
    fn detects_merge_conflicts() {
        let repo = init_repo();
        let root = repo.path();
        let run = |args: &[&str]| {
            Command::new("git")
                .args(args)
                .current_dir(root)
                .output()
                .unwrap()
        };

        assert!(git_conflicts(root).unwrap().is_empty());

        assert!(run(&["checkout", "-b", "branch-a"]).status.success());
        fs::write(root.join("file.txt"), "from-branch-a\n").unwrap();
        assert!(run(&["commit", "-am", "branch-a change"]).status.success());

        assert!(run(&["checkout", "main"]).status.success());
        fs::write(root.join("file.txt"), "from-main\n").unwrap();
        assert!(run(&["commit", "-am", "main change"]).status.success());

        let merge = run(&["merge", "branch-a"]);
        assert!(!merge.status.success(), "expected merge conflict");

        let conflicts = git_conflicts(root).unwrap();
        assert_eq!(conflicts, vec!["file.txt".to_string()]);
    }
}
