//! Update-availability checks for installed external plugins.
//!
//! An explicit action (CLI `aoe plugin outdated`, TUI `c`, the dashboard
//! `GET /api/plugins/updates`), never run during the registry's offline load
//! path. For a GitHub source it compares the lockfile's resolved commit against
//! `git ls-remote` of the requested ref (no clone, no REST rate limit); for a
//! local source it re-hashes the source directory against the lockfile tree
//! hash. Builtins have nothing to update and are skipped.
//!
//! Limitation: a `release-binary` plugin whose GitHub release asset is replaced
//! without a source-commit change is not detected here; `ls-remote` only sees
//! the source tree. That asset drift is out of scope for #2365.

use serde::Serialize;

use super::lockfile::Lockfile;
use super::source::PluginSource;

/// One plugin's update status, rendered identically by CLI / TUI / web.
#[derive(Debug, Clone, Serialize)]
pub struct UpdateStatus {
    pub id: String,
    pub source: String,
    /// The currently installed marker: a short commit (GitHub) or `local`.
    pub current: String,
    /// The newer marker when an update exists: a short commit for GitHub. `None`
    /// for a changed local tree (there is no commit to name) or when current.
    pub available: Option<String>,
    pub needs_update: bool,
    /// Why the check could not run for this plugin (missing lock, git absent,
    /// dead remote). Never silently treated as up-to-date.
    pub error: Option<String>,
}

/// How many plugins `outdated` checks at once.
const OUTDATED_CONCURRENCY: usize = 4;

/// One installed external plugin's identity, pulled off the registry before any
/// blocking work so nothing non-`Send` is held across an await.
struct Target {
    id: String,
    source: String,
}

/// Check every installed external plugin for an available update. Results are
/// sorted by id; per-plugin failures land in `error`, not as a hard error.
pub async fn outdated() -> Vec<UpdateStatus> {
    let targets: Vec<Target> = super::registry()
        .all()
        .iter()
        .filter_map(|p| {
            Some(Target {
                id: p.id().to_string(),
                source: p.source.clone()?,
            })
        })
        .collect();

    let lock = Lockfile::load();
    let lock_ref = lock.as_ref();
    // Each check is network- or disk-bound (ls-remote / release lookup /
    // re-hash); run a bounded number concurrently instead of serially.
    let mut out: Vec<UpdateStatus> = Vec::with_capacity(targets.len());
    for chunk in targets.chunks(OUTDATED_CONCURRENCY) {
        let checks: Vec<_> = chunk
            .iter()
            .map(|target| check_one(target, lock_ref))
            .collect();
        out.extend(futures_util::future::join_all(checks).await);
    }
    out.sort_by(|a, b| a.id.cmp(&b.id));
    out
}

async fn check_one(target: &Target, lock: Result<&Lockfile, &anyhow::Error>) -> UpdateStatus {
    let status = |current: String, available: Option<String>, error: Option<String>| UpdateStatus {
        id: target.id.clone(),
        source: target.source.clone(),
        needs_update: available.is_some(),
        current,
        available,
        error,
    };
    let err = |msg: String| status(String::new(), None, Some(msg));

    let lock = match lock {
        Ok(lock) => lock,
        // A corrupt or unreadable plugins.lock must surface as itself, not be
        // misreported as a missing entry across every plugin.
        Err(e) => return err(format!("reading plugins.lock: {e:#}")),
    };
    let Some(locked) = lock.get(&target.id) else {
        return err(format!(
            "no lockfile entry for {}; reinstall to record one",
            target.id
        ));
    };

    match PluginSource::parse(&target.source) {
        Ok(source @ PluginSource::Github { .. }) => {
            let Some(url) = source.github_clone_url() else {
                return err("github source without a clone url".to_string());
            };
            let Some(current_commit) = locked.resolved_commit.clone() else {
                return err("lockfile has no resolved commit".to_string());
            };
            // A no-`@ref` install tracks the latest-release channel, so compare
            // against the latest release tag rather than the moving default
            // branch HEAD. An explicit `@ref` is compared as-is. A no-`@ref`
            // source whose repo has no release has nothing to update to.
            let reference = match source.reference() {
                Some(r) => Some(r.to_string()),
                None => match resolve_latest_release(&source).await {
                    Ok(Some(tag)) => Some(tag),
                    Ok(None) => return status(short(&current_commit), None, None),
                    Err(e) => return err(format!("{e:#}")),
                },
            };
            let remote = tokio::task::spawn_blocking(move || {
                super::fetch::ls_remote(&url, reference.as_deref())
            })
            .await;
            match remote {
                Ok(Ok(remote_commit)) => {
                    let needs = !remote_commit.eq_ignore_ascii_case(&current_commit);
                    status(
                        short(&current_commit),
                        needs.then(|| short(&remote_commit)),
                        None,
                    )
                }
                Ok(Err(e)) => err(format!("{e:#}")),
                Err(e) => err(format!("ls-remote task failed: {e}")),
            }
        }
        Ok(PluginSource::Local(path)) => {
            let pinned = locked.tree_hash.clone();
            let probe = path.clone();
            let rehash =
                tokio::task::spawn_blocking(move || super::integrity::tree_hash(&probe)).await;
            match rehash {
                Ok(Ok(hash)) => {
                    let needs = !pinned.is_empty() && hash != pinned;
                    status(
                        "local".to_string(),
                        needs.then(|| "modified".to_string()),
                        None,
                    )
                }
                Ok(Err(e)) => err(format!("re-hashing {}: {e:#}", path.display())),
                Err(e) => err(format!("hash task failed: {e}")),
            }
        }
        Err(e) => err(format!("unparseable source {:?}: {e:#}", target.source)),
    }
}

/// The latest stable release tag for a GitHub source, or `None` when the repo
/// has none. Non-GitHub sources never reach this.
async fn resolve_latest_release(source: &PluginSource) -> anyhow::Result<Option<String>> {
    match source {
        PluginSource::Github { owner, repo, .. } => {
            super::fetch::latest_release_tag(owner, repo).await
        }
        PluginSource::Local(_) => Ok(None),
    }
}

fn short(commit: &str) -> String {
    commit.chars().take(8).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn short_truncates() {
        assert_eq!(short("abcdef0123456789"), "abcdef01");
        assert_eq!(short("abc"), "abc");
    }

    use super::super::lockfile::LockedPlugin;

    fn target(id: &str, source: &str) -> Target {
        Target {
            id: id.to_string(),
            source: source.to_string(),
        }
    }

    fn locked(source: &str, resolved: Option<&str>, tree_hash: &str) -> LockedPlugin {
        LockedPlugin {
            source: source.to_string(),
            requested_ref: None,
            resolved_commit: resolved.map(str::to_string),
            version: "1.0.0".to_string(),
            manifest_hash: "sha256:m".to_string(),
            tree_hash: tree_hash.to_string(),
            trust: "community".to_string(),
            release_tag: None,
            asset_name: None,
            asset_sha256: None,
        }
    }

    #[tokio::test]
    async fn corrupt_lockfile_surfaces_as_itself() {
        let err = anyhow::anyhow!("bad toml");
        let status = check_one(&target("acme.a", "gh:acme/a"), Err(&err)).await;
        assert!(!status.needs_update);
        assert!(status
            .error
            .as_deref()
            .is_some_and(|e| e.contains("reading plugins.lock") && e.contains("bad toml")));
    }

    #[tokio::test]
    async fn missing_lock_entry_and_missing_commit_are_errors() {
        let lock = Lockfile::default();
        let status = check_one(&target("acme.a", "gh:acme/a"), Ok(&lock)).await;
        assert!(status
            .error
            .as_deref()
            .is_some_and(|e| e.contains("no lockfile entry")));

        let mut lock = Lockfile::default();
        lock.upsert("acme.a", locked("gh:acme/a", None, ""));
        let status = check_one(&target("acme.a", "gh:acme/a@v1"), Ok(&lock)).await;
        assert!(status
            .error
            .as_deref()
            .is_some_and(|e| e.contains("no resolved commit")));
    }

    #[tokio::test]
    async fn commit_pinned_github_source_compares_without_network() {
        let sha = "0123456789abcdef0123456789abcdef01234567";
        let other = "fedcba9876543210fedcba9876543210fedcba98";
        let mut lock = Lockfile::default();
        lock.upsert("acme.a", locked("gh:acme/a", Some(sha), ""));

        let current = check_one(&target("acme.a", &format!("gh:acme/a@{sha}")), Ok(&lock)).await;
        assert_eq!(current.error, None);
        assert!(!current.needs_update);
        assert_eq!(current.current, short(sha));

        let moved = check_one(&target("acme.a", &format!("gh:acme/a@{other}")), Ok(&lock)).await;
        assert_eq!(moved.error, None);
        assert!(moved.needs_update);
        assert_eq!(moved.available.as_deref(), Some(short(other).as_str()));
    }

    #[tokio::test]
    async fn local_source_detects_tree_hash_drift() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("aoe-plugin.toml"), b"id = \"acme.local\"\n").unwrap();
        let pinned = crate::plugin::integrity::tree_hash(dir.path()).unwrap();
        let src = dir.path().display().to_string();

        let mut lock = Lockfile::default();
        lock.upsert("acme.local", locked(&src, None, &pinned));
        let same = check_one(&target("acme.local", &src), Ok(&lock)).await;
        assert_eq!(same.error, None);
        assert!(!same.needs_update);
        assert_eq!(same.current, "local");

        std::fs::write(dir.path().join("extra.txt"), b"changed").unwrap();
        let drifted = check_one(&target("acme.local", &src), Ok(&lock)).await;
        assert!(drifted.needs_update);
        assert_eq!(drifted.available.as_deref(), Some("modified"));

        // A pre-v2 lock (empty tree_hash) never reports a phantom update.
        let mut legacy = Lockfile::default();
        legacy.upsert("acme.local", locked(&src, None, ""));
        let status = check_one(&target("acme.local", &src), Ok(&legacy)).await;
        assert!(!status.needs_update);

        // A missing local source surfaces an error, not "up to date".
        let gone = dir.path().join("gone").display().to_string();
        let mut lock = Lockfile::default();
        lock.upsert("acme.gone", locked(&gone, None, &pinned));
        let status = check_one(&target("acme.gone", &gone), Ok(&lock)).await;
        assert!(status.error.is_some());
    }

    #[tokio::test]
    async fn unparseable_source_is_reported() {
        let mut lock = Lockfile::default();
        lock.upsert("acme.bad", locked("gh:../evil", Some("abc"), ""));
        let status = check_one(&target("acme.bad", "gh:../evil"), Ok(&lock)).await;
        assert!(status
            .error
            .as_deref()
            .is_some_and(|e| e.contains("unparseable source")));
    }
}
