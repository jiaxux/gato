//! `agent-of-empires worktree` command implementation

use anyhow::{bail, Result};
use clap::Subcommand;
use std::collections::HashSet;
use std::path::{Path, PathBuf};

use crate::git::{GitWorktree, WorktreeEntry};
use crate::session::Storage;

#[derive(Subcommand)]
pub enum WorktreeCommands {
    /// List all worktrees in current repository
    #[command(alias = "ls")]
    List,

    /// Show worktree information for a session
    Info {
        /// Session ID or title
        identifier: String,
    },

    /// Set worktree checkpoint metadata (comment and/or status) for a session
    Set {
        /// Session ID or title
        session: String,

        /// Checkpoint comment/note shown on the worktree card (pass empty string to clear)
        #[arg(long)]
        comment: Option<String>,

        /// Worktree status badge (e.g. wip, ready, in_review, blocked, merged; pass empty string to clear)
        #[arg(long)]
        status: Option<String>,
    },

    /// Cleanup orphaned worktrees
    Cleanup {
        /// Actually remove worktrees (default is dry-run)
        #[arg(short = 'f', long = "force")]
        force: bool,
    },
}

#[tracing::instrument(target = "cli.session", skip_all, fields(profile = %profile))]
pub fn run(profile: &str, command: WorktreeCommands) -> Result<()> {
    match command {
        WorktreeCommands::List => list_worktrees(),
        WorktreeCommands::Info { identifier } => show_info(profile, &identifier),
        WorktreeCommands::Set {
            session,
            comment,
            status,
        } => set_worktree_meta(profile, &session, comment, status),
        WorktreeCommands::Cleanup { force } => cleanup_orphaned(profile, force),
    }
}

fn list_worktrees() -> Result<()> {
    let current_dir = std::env::current_dir()?;

    if !GitWorktree::is_git_repo(&current_dir) {
        bail!("Not in a git repository\nTip: Navigate to a git repository first");
    }

    let main_repo = GitWorktree::find_main_repo(&current_dir)?;
    let git_wt = GitWorktree::new(main_repo)?;

    let worktrees = git_wt.list_worktrees()?;
    let home = dirs::home_dir();

    println!("Git Worktrees:\n");
    println!("{:<40} {:<30} {:<10}", "PATH", "BRANCH", "TYPE");
    println!("{}", "=".repeat(80));

    for wt in &worktrees {
        let branch = wt.branch.clone().unwrap_or_else(|| {
            if wt.is_detached {
                "(detached)".to_string()
            } else {
                "(unknown)".to_string()
            }
        });

        let wt_type = if wt.path == git_wt.repo_path {
            "main"
        } else {
            "worktree"
        };

        let shortened_path =
            super::shorten_path_with_home(&wt.path.to_string_lossy(), home.as_deref());

        println!("{:<40} {:<30} {:<10}", shortened_path, branch, wt_type);
    }

    println!("\nTotal: {} worktrees", worktrees.len());

    Ok(())
}

fn show_info(profile: &str, identifier: &str) -> Result<()> {
    let storage = Storage::open_unwatched(profile)?;
    let (instances, _) = storage.load_with_groups()?;

    let session = super::resolve_session(identifier, &instances)?;

    if let Some(wt_info) = &session.worktree_info {
        println!("Worktree Information:\n");
        println!("  Session:       {}", session.title);
        println!("  Branch:        {}", wt_info.branch);
        println!("  Worktree Path: {}", session.project_path);
        println!("  Main Repo:     {}", wt_info.main_repo_path);
        println!(
            "  Managed by Gato: {}",
            if wt_info.managed_by_aoe { "Yes" } else { "No" }
        );
        println!(
            "  Created at:    {}",
            wt_info.created_at.format("%Y-%m-%d %H:%M:%S")
        );
        if let Some(status) = &session.workspace_status {
            println!("  Card Status:   {}", status);
        }
        if let Some(comment) = &session.comment {
            println!("  Comment:       {}", comment);
        }

        // Check if worktree still exists
        let worktree_path = PathBuf::from(&session.project_path);
        if worktree_path.exists() {
            println!("\n  Status:        ✓ Worktree exists");
        } else {
            println!("\n  Status:        ✗ Worktree missing (orphaned session)");
            println!("  Tip:           Run 'gato worktree cleanup' to remove orphaned sessions");
        }
    } else if let Some(ws_info) = &session.workspace_info {
        println!("Workspace Information:\n");
        println!("  Session:       {}", session.title);
        println!("  Branch:        {}", ws_info.branch);
        println!("  Workspace Dir: {}", ws_info.workspace_dir);
        println!("  Repos:         {}", ws_info.repos.len());
        println!(
            "  Cleanup on delete: {}",
            if ws_info.cleanup_on_delete {
                "Yes"
            } else {
                "No"
            }
        );
        println!(
            "  Created at:    {}",
            ws_info.created_at.format("%Y-%m-%d %H:%M:%S")
        );
        println!();
        for repo in &ws_info.repos {
            println!("  Repository: {}", repo.name);
            println!("    Source:    {}", repo.source_path);
            println!("    Worktree:  {}", repo.worktree_path);
            println!("    Main Repo: {}", repo.main_repo_path);
            println!(
                "    Managed:   {}",
                if repo.managed_by_aoe { "Yes" } else { "No" }
            );
            let wt_path = PathBuf::from(&repo.worktree_path);
            if wt_path.exists() {
                println!("    Status:    Exists");
            } else {
                println!("    Status:    Missing");
            }
            println!();
        }
    } else {
        bail!(
            "Session '{}' is not associated with a worktree",
            session.title
        );
    }

    Ok(())
}

/// Update `comment` and/or `workspace_status` on the resolved session in `profile`.
pub fn set_worktree_meta(
    profile: &str,
    identifier: &str,
    comment: Option<String>,
    status: Option<String>,
) -> Result<()> {
    if comment.is_none() && status.is_none() {
        bail!("Specify at least one of --comment <text> or --status <status>");
    }

    let storage = Storage::open_unwatched(profile)?;
    let (instances, _) = storage.load_with_groups()?;
    let resolved = super::resolve_session(identifier, &instances)?;
    let target_id = resolved.id.clone();
    let target_title = resolved.title.clone();

    let next_comment = comment.map(|raw| {
        let trimmed = raw.trim();
        if trimmed.is_empty() {
            None
        } else {
            Some(trimmed.chars().take(1000).collect::<String>())
        }
    });
    let next_status = status.map(|raw| {
        let trimmed = raw.trim();
        if trimmed.is_empty() {
            None
        } else {
            Some(trimmed.chars().take(64).collect::<String>())
        }
    });

    let c_clone = next_comment.clone();
    let s_clone = next_status.clone();
    storage.update(|all_instances, _| {
        let inst = all_instances
            .iter_mut()
            .find(|i| i.id == target_id)
            .ok_or_else(|| anyhow::anyhow!("Session '{target_title}' disappeared before update"))?;
        if let Some(c) = c_clone.clone() {
            inst.comment = c;
        }
        if let Some(s) = s_clone.clone() {
            inst.workspace_status = s;
        }
        Ok(())
    })?;

    println!(
        "Updated worktree metadata for '{}' ({}):",
        target_title, target_id
    );
    if let Some(c) = next_comment {
        match c {
            Some(text) => println!("  comment: {}", text),
            None => println!("  comment: (cleared)"),
        }
    }
    if let Some(s) = next_status {
        match s {
            Some(val) => println!("  status:  {}", val),
            None => println!("  status:  (cleared)"),
        }
    }

    Ok(())
}

fn normalize_path(path: &Path) -> PathBuf {
    std::fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf())
}

fn insert_tracked_paths(tracked: &mut HashSet<PathBuf>, instances: &[crate::session::Instance]) {
    for inst in instances {
        if !inst.project_path.is_empty() {
            tracked.insert(normalize_path(Path::new(&inst.project_path)));
        }
        if let Some(pre) = &inst.pre_trash_project_path {
            if !pre.is_empty() {
                tracked.insert(normalize_path(Path::new(pre)));
            }
        }
        for repo in inst.all_repos() {
            if !repo.worktree_path.is_empty() {
                tracked.insert(normalize_path(Path::new(&repo.worktree_path)));
            }
        }
    }
}

/// Collect every worktree path referenced by any session across ALL profiles
/// (not just the active profile), including multi-repo workspace repos and
/// canonicalized symlink paths, so `worktree cleanup --force` never deletes a
/// worktree owned by another profile or workspace repo.
fn collect_all_profiles_tracked_paths(
    current_instances: &[crate::session::Instance],
) -> HashSet<PathBuf> {
    let mut tracked = HashSet::new();
    insert_tracked_paths(&mut tracked, current_instances);
    if let Ok(profiles) = crate::session::list_profiles() {
        for profile_name in profiles {
            if let Ok(profile_storage) = Storage::open_unwatched(&profile_name) {
                if let Ok((profile_instances, _)) = profile_storage.load_with_groups() {
                    insert_tracked_paths(&mut tracked, &profile_instances);
                }
            }
        }
    }
    tracked
}

/// Split a repo's worktrees into the ones `cleanup` may remove and the ones it
/// must leave alone, dropping the main worktree and anything a session still
/// points at.
///
/// Having no session normally makes a worktree garbage, but not when it holds a
/// branch git states is the repo's default: in a bare-repo layout that checkout
/// is the default branch's only working tree, and cleanup removes with force, so
/// reaping it would destroy infrastructure the moment its session went away
/// (#3215).
fn partition_orphaned_worktrees(
    worktrees: Vec<WorktreeEntry>,
    main_repo: &Path,
    tracked_paths: &HashSet<PathBuf>,
    protected_branches: &HashSet<String>,
) -> (Vec<WorktreeEntry>, Vec<WorktreeEntry>) {
    let main_repo_norm = normalize_path(main_repo);
    worktrees
        .into_iter()
        .filter(|wt| {
            let wt_norm = normalize_path(&wt.path);
            wt.path != main_repo
                && wt_norm != main_repo_norm
                && !tracked_paths.contains(&wt.path)
                && !tracked_paths.contains(&wt_norm)
        })
        .partition(|wt| {
            !wt.branch
                .as_ref()
                .is_some_and(|b| protected_branches.contains(b))
        })
}

fn cleanup_orphaned(profile: &str, force: bool) -> Result<()> {
    let storage = Storage::open_unwatched(profile)?;
    let (instances, _groups) = storage.load_with_groups()?;

    let mut orphaned_sessions = Vec::new();
    let mut orphaned_worktrees = Vec::new();

    // Find sessions with missing worktrees
    for inst in &instances {
        if let Some(_wt_info) = &inst.worktree_info {
            let worktree_path = PathBuf::from(&inst.project_path);
            if !worktree_path.exists() {
                orphaned_sessions.push(inst.clone());
            }
        } else if let Some(ws_info) = &inst.workspace_info {
            // Check if workspace dir exists
            let ws_path = PathBuf::from(&ws_info.workspace_dir);
            if !ws_path.exists() {
                orphaned_sessions.push(inst.clone());
            }
        }
    }

    // Find worktrees not associated with any session across ALL profiles
    let mut protected_worktrees = Vec::new();
    let mut git_wt_handle: Option<GitWorktree> = None;
    let current_dir = std::env::current_dir()?;
    if GitWorktree::is_git_repo(&current_dir) {
        let main_repo = GitWorktree::find_main_repo(&current_dir)?;
        let git_wt = GitWorktree::new(main_repo)?;
        let worktrees = git_wt.list_worktrees()?;
        let tracked = collect_all_profiles_tracked_paths(&instances);

        (orphaned_worktrees, protected_worktrees) = partition_orphaned_worktrees(
            worktrees,
            &git_wt.repo_path,
            &tracked,
            &git_wt.protected_default_branch_names()?,
        );
        git_wt_handle = Some(git_wt);
    }

    if !protected_worktrees.is_empty() {
        println!("Skipped (default-branch checkouts, never removed):\n");
        for wt in &protected_worktrees {
            let unknown = "(unknown)".to_string();
            let branch = wt.branch.as_ref().unwrap_or(&unknown);
            println!("  • {}", wt.path.display());
            println!("    Branch: {}", branch);
        }
        println!();
    }

    if orphaned_sessions.is_empty() && orphaned_worktrees.is_empty() {
        println!("✓ No orphaned worktrees or sessions found");
        return Ok(());
    }

    // Report findings
    if !orphaned_sessions.is_empty() {
        println!("Orphaned Sessions (worktree deleted but session remains):\n");
        for inst in &orphaned_sessions {
            println!("  • {} ({})", inst.title, inst.id);
            println!("    Missing worktree: {}", inst.project_path);
        }
        println!();
    }

    if !orphaned_worktrees.is_empty() {
        println!("Orphaned Worktrees (worktree exists but no session):\n");
        for wt in &orphaned_worktrees {
            let unknown = "(unknown)".to_string();
            let branch = wt.branch.as_ref().unwrap_or(&unknown);
            println!("  • {}", wt.path.display());
            println!("    Branch: {}", branch);
        }
        println!();
    }

    if !force {
        println!("This is a dry-run. Use --force to actually remove orphaned items.");
        println!();
        println!("What would be cleaned up:");
        println!("  - {} orphaned sessions", orphaned_sessions.len());
        println!("  - {} orphaned worktrees", orphaned_worktrees.len());
        return Ok(());
    }

    // Actual cleanup with force flag
    use std::io::{self, Write};

    print!("\nProceed with cleanup? This will:\n");
    println!("  - Remove {} sessions from Gato", orphaned_sessions.len());
    println!(
        "  - Delete {} worktree directories",
        orphaned_worktrees.len()
    );
    print!("(y/N): ");
    io::stdout().flush()?;

    let mut response = String::new();
    io::stdin().read_line(&mut response)?;
    let response = response.trim().to_lowercase();

    if response != "y" && response != "yes" {
        println!("Cleanup cancelled");
        return Ok(());
    }

    let mut removed_count = 0;

    // Remove orphaned sessions
    if !orphaned_sessions.is_empty() {
        let orphan_ids: HashSet<String> = orphaned_sessions.iter().map(|o| o.id.clone()).collect();
        storage.update(|all_instances, _groups| {
            all_instances.retain(|inst| !orphan_ids.contains(&inst.id));
            Ok(())
        })?;

        removed_count += orphaned_sessions.len();
        println!("✓ Removed {} orphaned sessions", orphaned_sessions.len());
    }

    // Remove orphaned worktrees (reusing the GitWorktree opened above)
    if let Some(git_wt) = git_wt_handle
        .as_ref()
        .filter(|_| !orphaned_worktrees.is_empty())
    {
        for wt in &orphaned_worktrees {
            match git_wt.remove_worktree(&wt.path, true) {
                Ok(_) => {
                    println!("✓ Removed worktree: {}", wt.path.display());
                    removed_count += 1;
                }
                Err(e) => {
                    eprintln!("✗ Failed to remove {}: {}", wt.path.display(), e);
                }
            }
        }
    }

    println!("\n✓ Cleanup complete: {} items removed", removed_count);

    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::session::{Instance, WorkspaceInfo, WorkspaceRepo};
    use chrono::Utc;

    fn entry(path: &str, branch: Option<&str>) -> WorktreeEntry {
        WorktreeEntry {
            path: PathBuf::from(path),
            branch: branch.map(str::to_string),
            is_detached: branch.is_none(),
        }
    }

    /// #3215: cleanup removes with force, so a default branch's checkout must
    /// never reach its removal list, however orphaned it looks.
    #[test]
    fn partition_orphaned_worktrees_keeps_the_default_branch_out_of_the_removal_list() {
        let worktrees = vec![
            entry("/p/.bare", Some("main")),
            entry("/p/main", Some("main")),
            entry("/p/wt/tracked", Some("feature/tracked")),
            entry("/p/wt/orphan", Some("feature/orphan")),
            entry("/p/wt/detached", None),
        ];
        let tracked = HashSet::from([PathBuf::from("/p/wt/tracked")]);
        let protected = HashSet::from(["main".to_string()]);

        let (removable, kept) =
            partition_orphaned_worktrees(worktrees, Path::new("/p/.bare"), &tracked, &protected);

        assert_eq!(
            removable.iter().map(|w| w.path.clone()).collect::<Vec<_>>(),
            vec![
                PathBuf::from("/p/wt/orphan"),
                PathBuf::from("/p/wt/detached"),
            ],
            "the main worktree and tracked worktrees drop out; real orphans stay"
        );
        assert_eq!(
            kept.iter().map(|w| w.path.clone()).collect::<Vec<_>>(),
            vec![PathBuf::from("/p/main")]
        );
    }

    #[test]
    fn partition_orphaned_worktrees_protects_workspace_repos_and_symlinks() {
        let tmp = tempfile::tempdir().unwrap();
        let real_wt = tmp.path().join("real-repo-b");
        std::fs::create_dir_all(&real_wt).unwrap();
        let symlink_wt = tmp.path().join("link-repo-b");
        #[cfg(unix)]
        std::os::unix::fs::symlink(&real_wt, &symlink_wt).unwrap();
        #[cfg(not(unix))]
        let symlink_wt = real_wt.clone();

        let orphan_wt = tmp.path().join("orphan-wt");
        std::fs::create_dir_all(&orphan_wt).unwrap();

        let mut ws_inst = Instance::new("ws", "/tmp/ws-root");
        ws_inst.workspace_info = Some(WorkspaceInfo {
            branch: "feat/multi".to_string(),
            workspace_dir: "/tmp/ws-root".to_string(),
            repos: vec![
                WorkspaceRepo {
                    name: "repo-a".to_string(),
                    source_path: "/src/repo-a".to_string(),
                    branch: "feat/multi".to_string(),
                    worktree_path: "/tmp/ws-root/repo-a".to_string(),
                    main_repo_path: "/src/repo-a".to_string(),
                    managed_by_aoe: true,
                    branch_preexisting: false,
                    base_branch: None,
                    base_branch_override: None,
                },
                WorkspaceRepo {
                    name: "repo-b".to_string(),
                    source_path: "/src/repo-b".to_string(),
                    branch: "feat/multi".to_string(),
                    // Session recorded via symlinked path, while git reports real path.
                    worktree_path: symlink_wt.to_string_lossy().to_string(),
                    main_repo_path: "/src/repo-b".to_string(),
                    managed_by_aoe: true,
                    branch_preexisting: false,
                    base_branch: None,
                    base_branch_override: None,
                },
            ],
            created_at: Utc::now(),
            cleanup_on_delete: true,
        });

        let mut tracked = HashSet::new();
        insert_tracked_paths(&mut tracked, &[ws_inst]);

        let worktrees = vec![
            WorktreeEntry {
                path: PathBuf::from("/tmp/ws-root/repo-a"),
                branch: Some("feat/multi".to_string()),
                is_detached: false,
            },
            WorktreeEntry {
                path: real_wt.clone(),
                branch: Some("feat/multi".to_string()),
                is_detached: false,
            },
            WorktreeEntry {
                path: orphan_wt.clone(),
                branch: Some("feat/orphan".to_string()),
                is_detached: false,
            },
        ];

        let (removable, kept) = partition_orphaned_worktrees(
            worktrees,
            Path::new("/src/main"),
            &tracked,
            &HashSet::new(),
        );
        assert!(kept.is_empty());
        assert_eq!(
            removable.iter().map(|w| w.path.clone()).collect::<Vec<_>>(),
            vec![orphan_wt],
            "both workspace repo worktrees (including symlinked path) must be protected"
        );
    }

    #[test]
    #[serial_test::serial]
    fn collect_all_profiles_tracked_paths_protects_other_profile_worktrees() {
        let _guard = crate::session::test_support::isolate_app_dir();
        let tmp = tempfile::tempdir().unwrap();
        let other_wt = tmp.path().join("other-profile-wt");
        std::fs::create_dir_all(&other_wt).unwrap();

        let p1 = Storage::new_unwatched("prof-one").unwrap();
        p1.update(|insts, _| {
            insts.push(Instance::new("s1", "/tmp/p1-only"));
            Ok(())
        })
        .unwrap();

        let p2 = Storage::new_unwatched("prof-two").unwrap();
        p2.update(|insts, _| {
            insts.push(Instance::new("s2", &other_wt.to_string_lossy()));
            Ok(())
        })
        .unwrap();

        // Running cleanup from prof-one must still see prof-two's worktree as tracked.
        let (p1_instances, _) = p1.load_with_groups().unwrap();
        let tracked = collect_all_profiles_tracked_paths(&p1_instances);
        let worktrees = vec![WorktreeEntry {
            path: other_wt.clone(),
            branch: Some("feat/p2".to_string()),
            is_detached: false,
        }];
        let (removable, _) = partition_orphaned_worktrees(
            worktrees,
            Path::new("/src/main"),
            &tracked,
            &HashSet::new(),
        );
        assert!(
            removable.is_empty(),
            "worktree owned by another profile must never be marked orphaned"
        );
    }

    #[test]
    #[serial_test::serial]
    fn worktree_set_persists_and_clears_comment_and_status() {
        let _guard = crate::session::test_support::isolate_app_dir();
        let storage = Storage::new_unwatched("prof-meta").unwrap();
        let inst = Instance::new("my-feature", "/tmp/my-feature");
        let id = inst.id.clone();
        storage
            .update(|insts, _| {
                insts.push(inst);
                Ok(())
            })
            .unwrap();

        set_worktree_meta(
            "prof-meta",
            "my-feature",
            Some("waiting on review".to_string()),
            Some("in_review".to_string()),
        )
        .unwrap();

        let (loaded, _) = storage.load_with_groups().unwrap();
        let updated = loaded.iter().find(|i| i.id == id).unwrap();
        assert_eq!(updated.comment.as_deref(), Some("waiting on review"));
        assert_eq!(updated.workspace_status.as_deref(), Some("in_review"));

        // Passing empty string clears the field while omitted field stays intact.
        set_worktree_meta("prof-meta", &id, Some("".to_string()), None).unwrap();
        let (loaded, _) = storage.load_with_groups().unwrap();
        let cleared = loaded.iter().find(|i| i.id == id).unwrap();
        assert_eq!(cleared.comment, None);
        assert_eq!(cleared.workspace_status.as_deref(), Some("in_review"));

        // Passing neither flag fails with a helpful error.
        assert!(set_worktree_meta("prof-meta", &id, None, None).is_err());
    }
}
