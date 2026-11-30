//! Migration v002: Seed shared sandbox directories from existing named Docker volumes.
//!
//! Previously, agent auth was stored in named Docker volumes (e.g. `aoe-claude-auth`).
//! Now sandbox dirs are the only mechanism. This migration copies data from any
//! existing named volumes into the corresponding sandbox directories so users don't
//! lose their auth state.
//!
//! Uses a merge strategy: files from the volume are only copied if they don't already
//! exist in the sandbox dir. This means the migration is safe to run even if
//! sync_agent_config has already populated the sandbox dir with non-credential files.
//!
//! Old volumes are intentionally preserved after migration. Users can remove them
//! manually with `docker volume rm aoe-claude-auth aoe-opencode-auth ...`.

use anyhow::Result;
use std::path::Path;
use std::process::{Command, Stdio};
use std::time::Duration;
use tempfile::TempDir;
use tracing::info;

/// Mapping from legacy named volume to the host-relative sandbox directory.
struct VolumeMigration {
    volume_name: &'static str,
    /// Path relative to home where the sandbox dir lives (e.g. ".claude/sandbox").
    sandbox_rel: &'static str,
}

const VOLUME_MIGRATIONS: &[VolumeMigration] = &[
    VolumeMigration {
        volume_name: "aoe-claude-auth",
        sandbox_rel: ".claude/sandbox",
    },
    VolumeMigration {
        volume_name: "aoe-opencode-auth",
        sandbox_rel: ".local/share/opencode/sandbox",
    },
    VolumeMigration {
        volume_name: "aoe-codex-auth",
        sandbox_rel: ".codex/sandbox",
    },
    VolumeMigration {
        volume_name: "aoe-gemini-auth",
        sandbox_rel: ".gemini/sandbox",
    },
    VolumeMigration {
        volume_name: "aoe-vibe-auth",
        sandbox_rel: ".vibe/sandbox",
    },
];

/// Check whether Docker is available and the daemon is running.
fn docker_available() -> bool {
    Command::new("docker")
        .arg("info")
        .output()
        .map(|o| o.status.success())
        .unwrap_or(false)
}

/// Check whether a named Docker volume exists.
fn volume_exists(name: &str) -> bool {
    Command::new("docker")
        .args(["volume", "inspect", name])
        .output()
        .map(|o| o.status.success())
        .unwrap_or(false)
}

/// Find a container image available locally to use for volume extraction.
/// Tries the AOE sandbox image first, then small well-known images, then
/// falls back to whatever is locally available.
fn find_local_image() -> Option<String> {
    let candidates = [
        "ghcr.io/njbrake/aoe-sandbox:latest",
        "alpine",
        "busybox",
        "ubuntu",
    ];

    // Check well-known small images first.
    for candidate in candidates {
        let ok = Command::new("docker")
            .args(["image", "inspect", candidate])
            .output()
            .map(|o| o.status.success())
            .unwrap_or(false);
        if ok {
            return Some(candidate.to_string());
        }
    }

    // Fall back to any locally available image.
    let output = Command::new("docker")
        .args(["images", "-q", "--format", "{{.Repository}}:{{.Tag}}"])
        .output()
        .ok()?;
    let stdout = String::from_utf8_lossy(&output.stdout);
    stdout
        .lines()
        .next()
        .filter(|s| !s.is_empty() && !s.contains("<none>"))
        .map(|s| s.to_string())
}

/// Extract contents of a named volume into a private temporary directory
/// (0700 via `TempDir::new`, avoiding predictable `/tmp/aoe-migration-*`
/// paths) using a locally available image.
fn extract_volume_to_temp(volume_name: &str, image: &str) -> Result<TempDir> {
    let tmp = tempfile::Builder::new()
        .prefix("aoe-migration-")
        .tempdir()?;

    let tmp_str = tmp.path().to_string_lossy();
    let output = Command::new("docker")
        .args([
            "run",
            "--rm",
            "-v",
            &format!("{}:/vol", volume_name),
            "-v",
            &format!("{}:/host", tmp_str),
            image,
            "sh",
            "-c",
            "cp -a /vol/. /host/",
        ])
        .stdin(Stdio::null())
        .output()?;

    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr);
        anyhow::bail!(
            "Failed to extract volume {}: {}",
            volume_name,
            stderr.trim()
        );
    }

    Ok(tmp)
}

/// Merge files from src into dest, skipping files that already exist in dest.
/// This preserves any files that sync_agent_config has already placed.
fn merge_into(src: &Path, dest: &Path) -> Result<u32> {
    std::fs::create_dir_all(dest)?;
    let mut count = 0;

    for entry in std::fs::read_dir(src)? {
        let entry = entry?;
        let target = dest.join(entry.file_name());
        let metadata = match std::fs::symlink_metadata(entry.path()) {
            Ok(m) => m,
            Err(_) => continue,
        };

        if metadata.file_type().is_dir() {
            count += merge_into(&entry.path(), &target)?;
        } else if metadata.file_type().is_file() && !target.exists() {
            std::fs::copy(entry.path(), &target)?;
            count += 1;
        }
    }

    Ok(count)
}

pub fn run() -> Result<()> {
    let Some(home) = dirs::home_dir() else {
        info!("Cannot determine home directory, skipping volume migration");
        return Ok(());
    };
    run_in(&home)
}

fn run_in(home: &Path) -> Result<()> {
    if !docker_available() {
        info!("Docker not available, skipping volume migration");
        return Ok(());
    }

    // Check for legacy volumes BEFORE inspecting or pulling any container
    // images so clean/modern installs never pay for `docker image inspect` or
    // a 15s `docker pull alpine`.
    let existing_volumes: Vec<&VolumeMigration> = VOLUME_MIGRATIONS
        .iter()
        .filter(|m| volume_exists(m.volume_name))
        .collect();
    if existing_volumes.is_empty() {
        info!("No legacy auth volumes found, skipping volume migration");
        return Ok(());
    }

    // Find a locally available image to use for extraction. Avoids pulling
    // images (which can fail if Docker's credential helper has keychain issues).
    let image = match find_local_image() {
        Some(img) => {
            info!("Using local image '{}' for volume extraction", img);
            img
        }
        None => {
            // Try pulling alpine as a last resort, with a process-group timeout
            // so we don't hang on slow/absent networks or orphan children.
            info!("No local images found, attempting to pull alpine (15s timeout)");
            let mut pull_cmd = Command::new("docker");
            pull_cmd.args(["pull", "alpine"]).stdin(Stdio::null());
            match crate::process::run_with_timeout_process_group(
                &mut pull_cmd,
                Duration::from_secs(15),
            ) {
                Ok(Some(output)) if output.status.success() => "alpine".to_string(),
                _ => {
                    tracing::warn!(target: "migrations",
                        "No container images available for volume migration. \
                         Run 'docker pull alpine' manually and restart to retry."
                    );
                    return Ok(());
                }
            }
        }
    };

    for migration in existing_volumes {
        let sandbox_dir = home.join(migration.sandbox_rel);

        info!(
            "Merging data from named volume {} into {}",
            migration.volume_name,
            sandbox_dir.display()
        );

        // Extract to a private temp dir first, then merge only missing files.
        let tmp = match extract_volume_to_temp(migration.volume_name, &image) {
            Ok(t) => t,
            Err(e) => {
                tracing::warn!(target: "migrations", "Failed to extract volume {}: {}", migration.volume_name, e);
                continue;
            }
        };

        match merge_into(tmp.path(), &sandbox_dir) {
            Ok(n) => {
                info!(
                    "Merged {} new file(s) from volume {} into {}",
                    n,
                    migration.volume_name,
                    sandbox_dir.display()
                );
            }
            Err(e) => {
                tracing::warn!(target: "migrations",
                    "Failed to merge files from volume {}: {}",
                    migration.volume_name,
                    e
                );
            }
        }
        // `tmp` drops here, automatically removing the private extraction dir.
    }

    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use serial_test::serial;

    #[test]
    fn merge_into_copies_missing_files_and_preserves_existing() {
        let src = TempDir::new().unwrap();
        let dest = TempDir::new().unwrap();

        std::fs::create_dir_all(src.path().join("nested")).unwrap();
        std::fs::write(src.path().join("creds.json"), "from-volume").unwrap();
        std::fs::write(src.path().join("nested/token.txt"), "new-token").unwrap();

        // Pre-existing file in dest must NOT be overwritten.
        std::fs::write(dest.path().join("creds.json"), "already-present").unwrap();

        let copied = merge_into(src.path(), dest.path()).unwrap();
        assert_eq!(copied, 1);
        assert_eq!(
            std::fs::read_to_string(dest.path().join("creds.json")).unwrap(),
            "already-present"
        );
        assert_eq!(
            std::fs::read_to_string(dest.path().join("nested/token.txt")).unwrap(),
            "new-token"
        );
    }

    #[cfg(unix)]
    #[test]
    #[serial]
    fn skips_image_inspect_and_pull_when_no_legacy_volumes_exist() {
        use std::os::unix::fs::PermissionsExt;

        let dir = TempDir::new().unwrap();
        let log = dir.path().join("docker.log");
        let shim = dir.path().join("docker");
        std::fs::write(
            &shim,
            format!(
                "#!/bin/sh\necho \"$@\" >> {}\nif [ \"$1\" = \"info\" ]; then exit 0; fi\nexit 1\n",
                log.display()
            ),
        )
        .unwrap();
        std::fs::set_permissions(&shim, std::fs::Permissions::from_mode(0o755)).unwrap();

        let prev_path = std::env::var("PATH").unwrap_or_default();
        unsafe {
            std::env::set_var("PATH", format!("{}:{}", dir.path().display(), prev_path));
        }
        let home = TempDir::new().unwrap();
        run_in(home.path()).unwrap();
        unsafe {
            std::env::set_var("PATH", &prev_path);
        }

        let invocations = std::fs::read_to_string(&log).unwrap();
        assert!(
            !invocations.contains("image inspect") && !invocations.contains("pull "),
            "must not inspect or pull images when no legacy volumes exist: {invocations:?}"
        );
    }

    #[cfg(unix)]
    #[test]
    #[serial]
    fn extracts_existing_volume_via_private_tempdir_and_merges() {
        use std::os::unix::fs::PermissionsExt;

        let dir = TempDir::new().unwrap();
        let log = dir.path().join("docker.log");
        let shim = dir.path().join("docker");
        // Fake docker shim: reports aoe-claude-auth exists, alpine image exists,
        // and on `docker run` writes a credential file into the mounted `/host` dir.
        std::fs::write(
            &shim,
            format!(
                "#!/bin/sh\n\
                 echo \"$@\" >> {log}\n\
                 if [ \"$1\" = \"info\" ]; then exit 0; fi\n\
                 if [ \"$1\" = \"volume\" ] && [ \"$2\" = \"inspect\" ] && [ \"$3\" = \"aoe-claude-auth\" ]; then exit 0; fi\n\
                 if [ \"$1\" = \"image\" ] && [ \"$2\" = \"inspect\" ] && [ \"$3\" = \"alpine\" ]; then exit 0; fi\n\
                 if [ \"$1\" = \"run\" ]; then\n\
                   for arg in \"$@\"; do\n\
                     case \"$arg\" in\n\
                       *:/host) host_dir=${{arg%:/host}}; printf 'secret' > \"$host_dir/.credentials.json\"; exit 0 ;;\n\
                     esac\n\
                   done\n\
                 fi\n\
                 exit 1\n",
                log = log.display()
            ),
        )
        .unwrap();
        std::fs::set_permissions(&shim, std::fs::Permissions::from_mode(0o755)).unwrap();

        let prev_path = std::env::var("PATH").unwrap_or_default();
        unsafe {
            std::env::set_var("PATH", format!("{}:{}", dir.path().display(), prev_path));
        }
        let home = TempDir::new().unwrap();
        run_in(home.path()).unwrap();
        unsafe {
            std::env::set_var("PATH", &prev_path);
        }

        assert_eq!(
            std::fs::read_to_string(home.path().join(".claude/sandbox/.credentials.json")).unwrap(),
            "secret"
        );
        let invocations = std::fs::read_to_string(&log).unwrap();
        assert!(
            !invocations.contains("aoe-migration-aoe-claude-auth"),
            "must not use predictable /tmp/aoe-migration-<vol> path: {invocations:?}"
        );
    }
}
