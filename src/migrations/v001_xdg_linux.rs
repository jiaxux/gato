//! Migration v001: Move to XDG Base Directory on Linux
//!
//! Previously: ~/.agent-of-empires/
//! After:     $XDG_CONFIG_HOME/agent-of-empires/ (defaults to ~/.config/agent-of-empires/)
//!
//! This migration moves all data from the legacy location to the XDG-compliant location.
//! On non-Linux platforms, this is a no-op.

use anyhow::Result;
use tracing::debug;

#[cfg(any(target_os = "linux", test))]
use {std::fs, std::path::Path, tracing::info};

pub fn run() -> Result<()> {
    if cfg!(debug_assertions) {
        debug!("Skipping v001 XDG migration in debug build (dev namespace is isolated from release data)");
        return Ok(());
    }

    #[cfg(target_os = "linux")]
    {
        let home = dirs::home_dir().ok_or_else(|| anyhow::anyhow!("Cannot find home directory"))?;
        let legacy_dir = home.join(".agent-of-empires");

        let config_dir =
            dirs::config_dir().ok_or_else(|| anyhow::anyhow!("Cannot find config directory"))?;
        let xdg_dir = config_dir.join("agent-of-empires");

        migrate_legacy_to_xdg(&legacy_dir, &xdg_dir)?;
    }

    #[cfg(not(target_os = "linux"))]
    {
        debug!("XDG migration only applies to Linux, skipping");
    }

    Ok(())
}

/// Migrate `legacy_dir` into `xdg_dir` safely:
/// - Copies into a sibling staging `TempDir` and atomically renames into
///   `xdg_dir` so an interrupted copy never leaves a partial `xdg_dir` that
///   blocks retries.
/// - Inspects entries with `symlink_metadata` so symlinks (including directory
///   symlink cycles) are preserved verbatim rather than followed.
#[cfg(any(target_os = "linux", test))]
fn migrate_legacy_to_xdg(legacy_dir: &Path, xdg_dir: &Path) -> Result<bool> {
    if !legacy_dir.exists() {
        debug!("No legacy directory found, skipping XDG migration");
        return Ok(false);
    }

    if xdg_dir.exists() {
        debug!("XDG directory already exists, skipping migration");
        return Ok(false);
    }

    info!(
        "Migrating data from {} to {}",
        legacy_dir.display(),
        xdg_dir.display()
    );

    let xdg_parent = xdg_dir
        .parent()
        .ok_or_else(|| anyhow::anyhow!("XDG directory has no parent: {}", xdg_dir.display()))?;
    fs::create_dir_all(xdg_parent)?;

    let staging = tempfile::Builder::new()
        .prefix(".agent-of-empires-v001-")
        .tempdir_in(xdg_parent)?;
    copy_dir_recursive(legacy_dir, staging.path())?;

    // Atomically publish the completed copy to `xdg_dir`. If this fails,
    // `staging` drops and cleans itself up while `xdg_dir` remains absent.
    let staging_path = staging.path().to_path_buf();
    fs::rename(&staging_path, xdg_dir)?;
    // Disarm TempDir cleanup now that the directory was renamed into place.
    let _ = staging.keep();

    fs::remove_dir_all(legacy_dir)?;
    info!("Migration complete");
    Ok(true)
}

#[cfg(any(target_os = "linux", test))]
fn copy_dir_recursive(src: &Path, dst: &Path) -> Result<()> {
    fs::create_dir_all(dst)?;

    for entry in fs::read_dir(src)? {
        let entry = entry?;
        let src_path = entry.path();
        let dst_path = dst.join(entry.file_name());
        let meta = fs::symlink_metadata(&src_path)?;
        let file_type = meta.file_type();

        if file_type.is_symlink() {
            #[cfg(unix)]
            {
                let target = fs::read_link(&src_path)?;
                std::os::unix::fs::symlink(target, &dst_path)?;
            }
        } else if file_type.is_dir() {
            copy_dir_recursive(&src_path, &dst_path)?;
        } else if file_type.is_file() {
            fs::copy(&src_path, &dst_path)?;
        }
    }

    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn migrates_nested_files_and_removes_legacy_dir() {
        let tmp = tempfile::TempDir::new().unwrap();
        let legacy = tmp.path().join(".agent-of-empires");
        let xdg = tmp.path().join(".config/agent-of-empires");
        fs::create_dir_all(legacy.join("profiles/work")).unwrap();
        fs::write(legacy.join("config.toml"), "default_profile = \"work\"\n").unwrap();
        fs::write(legacy.join("profiles/work/sessions.json"), "[]").unwrap();

        assert!(migrate_legacy_to_xdg(&legacy, &xdg).unwrap());
        assert!(
            !legacy.exists(),
            "legacy dir should be removed after migration"
        );
        assert_eq!(
            fs::read_to_string(xdg.join("config.toml")).unwrap(),
            "default_profile = \"work\"\n"
        );
        assert_eq!(
            fs::read_to_string(xdg.join("profiles/work/sessions.json")).unwrap(),
            "[]"
        );

        // Re-running is a no-op.
        assert!(!migrate_legacy_to_xdg(&legacy, &xdg).unwrap());
    }

    #[cfg(unix)]
    #[test]
    fn preserves_symlinks_without_following_directory_cycles() {
        let tmp = tempfile::TempDir::new().unwrap();
        let legacy = tmp.path().join(".agent-of-empires");
        let xdg = tmp.path().join(".config/agent-of-empires");
        fs::create_dir_all(&legacy).unwrap();
        fs::write(legacy.join("real.txt"), "hello").unwrap();
        // Self-referential directory symlink would cause infinite recursion if followed.
        std::os::unix::fs::symlink(&legacy, legacy.join("loop_link")).unwrap();
        std::os::unix::fs::symlink("real.txt", legacy.join("file_link")).unwrap();

        assert!(migrate_legacy_to_xdg(&legacy, &xdg).unwrap());

        assert!(
            fs::symlink_metadata(xdg.join("loop_link"))
                .unwrap()
                .file_type()
                .is_symlink(),
            "directory symlink must be copied as symlink, not recursed"
        );
        assert_eq!(
            fs::read_link(xdg.join("file_link")).unwrap(),
            std::path::PathBuf::from("real.txt")
        );
        assert_eq!(fs::read_to_string(xdg.join("real.txt")).unwrap(), "hello");
    }

    #[test]
    fn skips_when_xdg_already_exists_or_legacy_missing() {
        let tmp = tempfile::TempDir::new().unwrap();
        let legacy = tmp.path().join(".agent-of-empires");
        let xdg = tmp.path().join(".config/agent-of-empires");

        assert!(!migrate_legacy_to_xdg(&legacy, &xdg).unwrap());

        fs::create_dir_all(&legacy).unwrap();
        fs::create_dir_all(&xdg).unwrap();
        fs::write(legacy.join("a.txt"), "legacy").unwrap();
        fs::write(xdg.join("b.txt"), "xdg").unwrap();

        assert!(!migrate_legacy_to_xdg(&legacy, &xdg).unwrap());
        assert!(legacy.join("a.txt").exists());
        assert!(xdg.join("b.txt").exists());
    }
}
