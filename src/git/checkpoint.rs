//! Workspace file checkpoints backed by lightweight git shadow trees.
//!
//! Snapshots the full working tree (tracked edits, deletions, and untracked
//! non-ignored files) using `git write-tree` against a temporary
//! `GIT_INDEX_FILE` so the user's real `.git/index` is never modified.
//!
//! Checkpoint metadata is stored per-worktree inside `$GIT_DIR/gato-checkpoints.json`,
//! keeping the working tree clean and automatically scoping checkpoints to
//! each linked worktree.

use std::ffi::OsStr;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

use anyhow::{bail, Context, Result};
use chrono::Utc;
use serde::{Deserialize, Serialize};

const CHECKPOINTS_FILE_NAME: &str = "gato-checkpoints.json";
const MAX_STORED_CHECKPOINTS: usize = 200;

/// A recorded workspace snapshot backed by a git tree object.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct WorkspaceCheckpoint {
    pub id: String,
    pub tree_sha: String,
    pub label: String,
    pub created_at: String,
    pub dirty_files: usize,
}

/// Outcome of restoring a workspace to a recorded checkpoint.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct RestoreCheckpointResult {
    pub ok: bool,
    pub restored_files: usize,
}

#[derive(Debug, Default, Serialize, Deserialize)]
struct CheckpointStore {
    #[serde(default)]
    checkpoints: Vec<WorkspaceCheckpoint>,
}

/// Resolve the worktree-local `$GIT_DIR` for `repo_path`.
fn resolve_git_dir(repo_path: &Path) -> Result<PathBuf> {
    let output = super::command::run_git(repo_path, ["rev-parse", "--git-dir"])
        .context("failed to run git rev-parse --git-dir")?;
    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr);
        bail!(
            "Path '{}' is not a git repository: {}",
            repo_path.display(),
            stderr.trim()
        );
    }
    let raw = String::from_utf8_lossy(&output.stdout).trim().to_string();
    let dir = PathBuf::from(&raw);
    if dir.is_absolute() {
        Ok(dir)
    } else {
        Ok(repo_path.join(dir))
    }
}

/// Run `git` with a dedicated temporary `GIT_INDEX_FILE` so the repository's
/// real index is never read or written.
fn run_git_with_index<I, S>(
    repo_path: &Path,
    index_file: &Path,
    args: I,
) -> Result<std::process::Output>
where
    I: IntoIterator<Item = S>,
    S: AsRef<OsStr>,
{
    let output = Command::new("git")
        .args(args)
        .current_dir(repo_path)
        .env("LC_ALL", "C")
        .env("GIT_INDEX_FILE", index_file)
        .output()
        .context("failed to execute git")?;
    Ok(output)
}

/// Snapshot the current working tree (tracked + untracked non-ignored files)
/// into a git tree object using an isolated temporary index.
fn write_working_tree_snapshot(repo_path: &Path) -> Result<String> {
    let temp_dir = tempfile::tempdir().context("failed to create temp dir for checkpoint index")?;
    let temp_index = temp_dir.path().join("index");

    let add_out = run_git_with_index(repo_path, &temp_index, ["add", "-A"])?;
    if !add_out.status.success() {
        bail!(
            "git add -A (temp index) failed: {}",
            String::from_utf8_lossy(&add_out.stderr).trim()
        );
    }

    let tree_out = run_git_with_index(repo_path, &temp_index, ["write-tree"])?;
    if !tree_out.status.success() {
        bail!(
            "git write-tree failed: {}",
            String::from_utf8_lossy(&tree_out.stderr).trim()
        );
    }

    let tree_sha = String::from_utf8_lossy(&tree_out.stdout).trim().to_string();
    if tree_sha.len() < 40 || !tree_sha.chars().all(|c| c.is_ascii_hexdigit()) {
        bail!("unexpected tree SHA from git write-tree: {tree_sha:?}");
    }
    Ok(tree_sha)
}

fn count_dirty_files(repo_path: &Path) -> Result<usize> {
    let output = super::command::run_git(repo_path, ["status", "--porcelain=v1"])
        .context("failed to run git status")?;
    if !output.status.success() {
        return Ok(0);
    }
    let count = String::from_utf8_lossy(&output.stdout)
        .lines()
        .filter(|line| !line.trim().is_empty())
        .count();
    Ok(count)
}

fn load_store(git_dir: &Path) -> Result<CheckpointStore> {
    let path = git_dir.join(CHECKPOINTS_FILE_NAME);
    match fs::read_to_string(&path) {
        Ok(content) => {
            let store: CheckpointStore =
                serde_json::from_str(&content).unwrap_or_else(|_| CheckpointStore::default());
            Ok(store)
        }
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(CheckpointStore::default()),
        Err(e) => Err(e).with_context(|| format!("failed to read {}", path.display())),
    }
}

fn save_store(git_dir: &Path, store: &CheckpointStore) -> Result<()> {
    let path = git_dir.join(CHECKPOINTS_FILE_NAME);
    let tmp_path = git_dir.join(format!(
        "{CHECKPOINTS_FILE_NAME}.{}.tmp",
        uuid::Uuid::new_v4()
    ));
    let payload = serde_json::to_vec_pretty(store)?;
    fs::write(&tmp_path, payload)
        .with_context(|| format!("failed to write {}", tmp_path.display()))?;
    fs::rename(&tmp_path, &path)
        .with_context(|| format!("failed to persist {}", path.display()))?;
    Ok(())
}

/// List recorded workspace checkpoints for `repo_path` (newest first).
pub fn list_checkpoints(repo_path: &Path) -> Result<Vec<WorkspaceCheckpoint>> {
    let git_dir = resolve_git_dir(repo_path)?;
    let mut store = load_store(&git_dir)?;
    store.checkpoints.reverse();
    Ok(store.checkpoints)
}

/// Snapshot the current working tree of `repo_path` into a git tree object
/// without modifying the real `.git/index`, and persist checkpoint metadata.
pub fn create_checkpoint(repo_path: &Path, label: Option<&str>) -> Result<WorkspaceCheckpoint> {
    let git_dir = resolve_git_dir(repo_path)?;
    let dirty_files = count_dirty_files(repo_path)?;
    let tree_sha = write_working_tree_snapshot(repo_path)?;

    let id = format!("cp-{}", &uuid::Uuid::new_v4().simple().to_string()[..12]);
    let now = Utc::now();
    let resolved_label = label
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
        .unwrap_or_else(|| format!("Checkpoint {}", now.format("%H:%M:%S")));

    let checkpoint = WorkspaceCheckpoint {
        id,
        tree_sha,
        label: resolved_label,
        created_at: now.to_rfc3339(),
        dirty_files,
    };

    let mut store = load_store(&git_dir)?;
    store.checkpoints.push(checkpoint.clone());
    if store.checkpoints.len() > MAX_STORED_CHECKPOINTS {
        let excess = store.checkpoints.len() - MAX_STORED_CHECKPOINTS;
        store.checkpoints.drain(0..excess);
    }
    save_store(&git_dir, &store)?;

    Ok(checkpoint)
}

/// Parse `git diff-tree -r --name-status -z <from_tree> <to_tree>` output into
/// `(status, path)` pairs.
fn parse_diff_tree_name_status_z(bytes: &[u8]) -> Vec<(String, String)> {
    let mut entries = Vec::new();
    let mut parts = bytes.split(|b| *b == 0);
    while let Some(status_raw) = parts.next() {
        if status_raw.is_empty() {
            continue;
        }
        let status = String::from_utf8_lossy(status_raw).to_string();
        let Some(path_raw) = parts.next() else {
            break;
        };
        let path = String::from_utf8_lossy(path_raw).to_string();
        if !path.is_empty() {
            entries.push((status, path));
        }
    }
    entries
}

fn prune_empty_parents(repo_root: &Path, removed_file: &Path) {
    let mut cur = removed_file.parent();
    while let Some(dir) = cur {
        if dir == repo_root || !dir.starts_with(repo_root) {
            break;
        }
        if fs::remove_dir(dir).is_err() {
            break;
        }
        cur = dir.parent();
    }
}

/// Restore the working tree of `repo_path` to match the recorded checkpoint
/// identified by `checkpoint_id` (or matching `tree_sha`), without modifying
/// HEAD or overwriting the user's real `.git/index`.
pub fn restore_checkpoint(
    repo_path: &Path,
    checkpoint_id: &str,
) -> Result<RestoreCheckpointResult> {
    let git_dir = resolve_git_dir(repo_path)?;
    let store = load_store(&git_dir)?;
    let target = store
        .checkpoints
        .iter()
        .find(|cp| cp.id == checkpoint_id || cp.tree_sha == checkpoint_id)
        .cloned()
        .ok_or_else(|| anyhow::anyhow!("Checkpoint '{checkpoint_id}' not found"))?;

    // Verify the snapshot tree still exists in git's object database.
    let verify = super::command::run_git(repo_path, ["cat-file", "-t", &target.tree_sha])?;
    if !verify.status.success() || String::from_utf8_lossy(&verify.stdout).trim() != "tree" {
        bail!(
            "Checkpoint tree '{}' is no longer present in git object database",
            target.tree_sha
        );
    }

    // Snapshot the current working tree (temp index) to determine exact diffs
    // (including newly created files that must be deleted to match `target`).
    let current_tree = write_working_tree_snapshot(repo_path)?;

    let diff_out = super::command::run_git(
        repo_path,
        [
            "diff-tree",
            "-r",
            "--no-renames",
            "--name-status",
            "-z",
            &current_tree,
            &target.tree_sha,
        ],
    )?;
    if !diff_out.status.success() {
        bail!(
            "git diff-tree failed: {}",
            String::from_utf8_lossy(&diff_out.stderr).trim()
        );
    }

    let changes = parse_diff_tree_name_status_z(&diff_out.stdout);
    let restored_files = changes.len();
    if restored_files == 0 {
        return Ok(RestoreCheckpointResult {
            ok: true,
            restored_files: 0,
        });
    }

    let repo_canonical = repo_path
        .canonicalize()
        .unwrap_or_else(|_| repo_path.to_path_buf());

    // Remove files that exist now (`current_tree`) but did not exist in the
    // checkpoint (`target.tree_sha`).
    for (status, rel_path) in &changes {
        if status.starts_with('D') {
            if rel_path.contains("..") || Path::new(rel_path).is_absolute() {
                continue;
            }
            let full_path = repo_canonical.join(rel_path);
            if let Ok(meta) = fs::symlink_metadata(&full_path) {
                if meta.is_dir() && !meta.file_type().is_symlink() {
                    let _ = fs::remove_dir_all(&full_path);
                } else {
                    let _ = fs::remove_file(&full_path);
                }
                prune_empty_parents(&repo_canonical, &full_path);
            }
        }
    }

    // Materialize the target tree into the working tree via a temporary index
    // so the real `.git/index` stays untouched.
    let temp_dir =
        tempfile::tempdir().context("failed to create temp dir for checkpoint restore")?;
    let restore_index = temp_dir.path().join("restore.index");

    let read_out = run_git_with_index(repo_path, &restore_index, ["read-tree", &target.tree_sha])?;
    if !read_out.status.success() {
        bail!(
            "git read-tree failed: {}",
            String::from_utf8_lossy(&read_out.stderr).trim()
        );
    }

    let checkout_out =
        run_git_with_index(repo_path, &restore_index, ["checkout-index", "-a", "-f"])?;
    if !checkout_out.status.success() {
        bail!(
            "git checkout-index failed: {}",
            String::from_utf8_lossy(&checkout_out.stderr).trim()
        );
    }

    // Refresh git's stat cache quietly (non-fatal if working tree has edits).
    let _ = super::command::run_git_quiet(repo_path, ["update-index", "-q", "--refresh"]);

    Ok(RestoreCheckpointResult {
        ok: true,
        restored_files,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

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
        fs::write(dir.path().join("tracked.txt"), "initial\n").unwrap();
        fs::write(dir.path().join("keep.txt"), "keep-me\n").unwrap();
        run(&["add", "."]);
        run(&["commit", "-m", "initial commit"]);
        dir
    }

    #[test]
    fn snapshot_and_restore_preserves_real_index_and_reverts_dirty_and_untracked_files() {
        let repo = init_repo();
        let root = repo.path();

        // Stage a change in the real index BEFORE creating the checkpoint.
        fs::write(root.join("staged_real.txt"), "real staged content\n").unwrap();
        let stage_out = Command::new("git")
            .args(["add", "staged_real.txt"])
            .current_dir(root)
            .output()
            .unwrap();
        assert!(stage_out.status.success());

        // Make a dirty tracked edit + an untracked file at checkpoint time.
        fs::write(root.join("tracked.txt"), "checkpoint-v1\n").unwrap();
        fs::write(root.join("untracked_at_cp.txt"), "hello-cp\n").unwrap();

        let cp = create_checkpoint(root, Some("Turn 1")).unwrap();
        assert_eq!(cp.label, "Turn 1");
        assert_eq!(cp.tree_sha.len(), 40);
        assert!(cp.dirty_files >= 2);

        // Verify the real index still only has staged_real.txt staged (not untracked_at_cp.txt).
        let cached = Command::new("git")
            .args(["diff", "--cached", "--name-only"])
            .current_dir(root)
            .output()
            .unwrap();
        let staged_list = String::from_utf8_lossy(&cached.stdout);
        assert!(staged_list.contains("staged_real.txt"));
        assert!(
            !staged_list.contains("untracked_at_cp.txt"),
            "checkpoint must not pollute real git index: {staged_list}"
        );

        // Mutate workspace after checkpoint: overwrite tracked, delete untracked, add junk file.
        fs::write(root.join("tracked.txt"), "corrupted-v2\n").unwrap();
        fs::remove_file(root.join("untracked_at_cp.txt")).unwrap();
        fs::create_dir_all(root.join("nested/dir")).unwrap();
        fs::write(root.join("nested/dir/junk.txt"), "remove me\n").unwrap();

        let listed = list_checkpoints(root).unwrap();
        assert_eq!(listed.len(), 1);
        assert_eq!(listed[0].id, cp.id);

        // Restore checkpoint.
        let res = restore_checkpoint(root, &cp.id).unwrap();
        assert!(res.ok);
        assert_eq!(res.restored_files, 3);
        assert_eq!(
            fs::read_to_string(root.join("tracked.txt")).unwrap(),
            "checkpoint-v1\n"
        );
        assert_eq!(
            fs::read_to_string(root.join("untracked_at_cp.txt")).unwrap(),
            "hello-cp\n"
        );
        assert!(!root.join("nested/dir/junk.txt").exists());
        assert!(!root.join("nested").exists());

        // Real index must still have staged_real.txt intact.
        let cached_after = Command::new("git")
            .args(["diff", "--cached", "--name-only"])
            .current_dir(root)
            .output()
            .unwrap();
        let staged_after = String::from_utf8_lossy(&cached_after.stdout);
        assert!(staged_after.contains("staged_real.txt"));
        assert!(!staged_after.contains("untracked_at_cp.txt"));
    }

    #[test]
    fn restore_unknown_checkpoint_errors() {
        let repo = init_repo();
        let err = restore_checkpoint(repo.path(), "cp-nonexistent").unwrap_err();
        assert!(err.to_string().contains("not found"));
    }
}
