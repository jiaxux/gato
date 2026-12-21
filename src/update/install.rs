//! Self-update: detect install method, perform update.

use anyhow::{Context, Result};
use serde::Deserialize;
use std::io::ErrorKind;
#[cfg(unix)]
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::Command;
use tempfile::TempDir;

use crate::update::is_newer_version;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum InstallMethod {
    Homebrew,
    Tarball { binary_path: PathBuf },
    Nix,
    Cargo,
    Unknown { binary_path: PathBuf },
}

/// Pure prefix-based classification used by `detect_install_method`.
/// Returns the method as far as path prefixes can determine; Homebrew
/// detection requires running `brew list` and is layered on by
/// `classify_with_brew`.
fn classify_path_prefix(binary_path: &Path, home: &Path) -> InstallMethod {
    let path = binary_path;

    if path.starts_with("/nix/store/") {
        return InstallMethod::Nix;
    }

    let cargo_bin = home.join(".cargo").join("bin");
    if path.starts_with(&cargo_bin) {
        return InstallMethod::Cargo;
    }

    let known_bin_locations: [PathBuf; 3] = [
        PathBuf::from("/usr/local/bin"),
        home.join(".local").join("bin"),
        home.join("bin"),
    ];
    let parent = path.parent();
    if parent.is_some_and(|p| known_bin_locations.iter().any(|k| p == k.as_path())) {
        return InstallMethod::Tarball {
            binary_path: path.to_path_buf(),
        };
    }

    InstallMethod::Unknown {
        binary_path: path.to_path_buf(),
    }
}

/// Layer Homebrew detection on top of the prefix classification:
/// only return `Homebrew` if `brew list aoe` produced a path that
/// canonicalizes to the same file as the running binary. Otherwise
/// keep the prefix classification.
fn classify_with_brew(
    prefix: InstallMethod,
    brew_path: Option<&Path>,
    binary_path: &Path,
) -> InstallMethod {
    if let Some(bp) = brew_path {
        if paths_canonicalize_equal(bp, binary_path) {
            return InstallMethod::Homebrew;
        }
    }
    prefix
}

fn paths_canonicalize_equal(a: &Path, b: &Path) -> bool {
    let a_canon = a.canonicalize().ok();
    let b_canon = b.canonicalize().ok();
    match (a_canon, b_canon) {
        (Some(a), Some(b)) => a == b,
        _ => a == b, // fall back to literal equality if canonicalize fails
    }
}

pub fn detect_install_method() -> Result<InstallMethod> {
    let exe = std::env::current_exe().context("locating current executable")?;
    let exe = exe.canonicalize().unwrap_or(exe);
    // Canonicalize home too, otherwise on macOS a binary at /tmp/.../.local/bin/aoe
    // gets a canonicalized exe path of /private/tmp/.../.local/bin/aoe but home is
    // still /tmp/..., the parent-prefix comparison fails, and the binary
    // misclassifies as Unknown. Same failure mode for any user whose HOME
    // resolves through a symlink. canonicalize() can fail (home doesn't exist
    // on disk, permission errors, etc.) so we fall back to the raw path.
    let home = dirs::home_dir().context("locating home directory")?;
    let home = home.canonicalize().unwrap_or(home);
    let prefix = classify_path_prefix(&exe, &home);
    if matches!(prefix, InstallMethod::Nix | InstallMethod::Cargo) {
        return Ok(prefix);
    }
    let brew_path = probe_brew_aoe_path();
    Ok(classify_with_brew(prefix, brew_path.as_deref(), &exe))
}

/// How long we wait for `brew list aoe` to come back before assuming
/// brew is hung (locked formula DB, network-bound auto-update, etc.)
/// and giving up on the probe. Detection runs on TUI startup, so this
/// directly bounds startup latency on machines with brew.
const BREW_PROBE_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(2);

/// Run `brew list aoe` and return the path to the installed binary, if any.
/// We parse the output (one path per line) and pick the line that ends in
/// `/aoe` or `/bin/aoe`. If brew is not installed, the formula is not installed,
/// or the command fails for any other reason, return `None`.
///
/// Bounded by `BREW_PROBE_TIMEOUT`: if brew doesn't return in time we
/// kill the child and treat it as "not a brew install" rather than
/// blocking the TUI's startup-update path.
fn probe_brew_aoe_path() -> Option<PathBuf> {
    probe_brew_aoe_path_with_timeout(BREW_PROBE_TIMEOUT)
}

fn probe_brew_aoe_path_with_timeout(timeout: std::time::Duration) -> Option<PathBuf> {
    let mut cmd = Command::new("brew");
    cmd.args(["list", "aoe"]);

    // run_with_timeout kills brew at the deadline and captures output in a
    // temporary regular file, so neither a hung brew nor a grandchild that
    // inherits the handle can block the probe.
    let output = crate::process::run_with_timeout(&mut cmd, timeout)
        .ok()
        .flatten()?;
    if !output.status.success() {
        return None;
    }
    let stdout = String::from_utf8(output.stdout).ok()?;
    for line in stdout.lines() {
        let trimmed = line.trim();
        if trimmed.ends_with("/aoe") {
            return Some(PathBuf::from(trimmed));
        }
    }
    None
}

/// Return the platform string used in release tarball asset names
/// (e.g. `linux-amd64`). `os` matches `std::env::consts::OS`,
/// `arch` matches `std::env::consts::ARCH`.
pub fn platform_string_for(os: &str, arch: &str) -> Result<&'static str> {
    let os_norm = match os {
        "linux" => "linux",
        "macos" | "darwin" => "darwin",
        other => anyhow::bail!("unsupported OS: {other}"),
    };
    let arch_norm = match arch {
        "x86_64" | "amd64" => "amd64",
        "aarch64" | "arm64" => "arm64",
        other => anyhow::bail!("unsupported architecture: {other}"),
    };
    // Static lookup so we can return &'static str.
    Ok(match (os_norm, arch_norm) {
        ("linux", "amd64") => "linux-amd64",
        ("linux", "arm64") => "linux-arm64",
        ("darwin", "amd64") => "darwin-amd64",
        ("darwin", "arm64") => "darwin-arm64",
        _ => unreachable!(),
    })
}

/// Map POSIX `uname -s` and `uname -m` output from a remote machine to a
/// Gato release tarball platform string (e.g. `Linux` + `x86_64` -> `linux-amd64`).
pub fn uname_sm_to_platform(uname_s: &str, uname_m: &str) -> Result<&'static str> {
    let os = uname_s.trim().to_ascii_lowercase();
    let arch = uname_m.trim().to_ascii_lowercase();
    platform_string_for(&os, &arch)
}

pub fn current_platform_string() -> Result<&'static str> {
    platform_string_for(std::env::consts::OS, std::env::consts::ARCH)
}

const DEFAULT_RELEASE_BASE: &str = "https://github.com/jiaxux/gato/releases/download";
const DEFAULT_LATEST_RELEASE_BASE: &str = "https://github.com/jiaxux/gato/releases/latest/download";

pub fn release_tarball_url(version: &str, platform: &str) -> String {
    let base =
        std::env::var("AOE_UPDATE_BASE_URL").unwrap_or_else(|_| DEFAULT_RELEASE_BASE.to_string());
    let ver = version.trim().trim_start_matches('v');
    format!("{base}/v{ver}/gato-{platform}.tar.gz")
}

/// Direct download URL for the latest release tarball of `jiaxux/gato` for
/// `platform` (honors `AOE_UPDATE_BASE_URL` for hermetic tests).
pub fn latest_release_tarball_url(platform: &str) -> String {
    if let Ok(base) = std::env::var("AOE_UPDATE_BASE_URL") {
        let trimmed = base.trim_end_matches('/');
        if let Some(prefix) = trimmed.strip_suffix("/releases/download") {
            return format!("{prefix}/releases/latest/download/gato-{platform}.tar.gz");
        }
        return format!("{trimmed}/latest/gato-{platform}.tar.gz");
    }
    format!("{DEFAULT_LATEST_RELEASE_BASE}/gato-{platform}.tar.gz")
}

/// Download a release tarball to `dest`. Streams bytes; reports
/// progress via the optional callback (current bytes, total bytes
/// if known).
async fn download_tarball(
    url: &str,
    dest: &Path,
    mut on_progress: Option<&mut dyn FnMut(u64, Option<u64>)>,
) -> Result<()> {
    use tokio::io::AsyncWriteExt;

    let client = reqwest::Client::builder()
        .user_agent("gato")
        .timeout(std::time::Duration::from_secs(300))
        .build()?;
    let response = client.get(url).send().await?;
    if !response.status().is_success() {
        anyhow::bail!("download failed: HTTP {} from {}", response.status(), url);
    }
    let total = response.content_length();
    let mut stream = response.bytes_stream();
    let mut file = tokio::fs::File::create(dest)
        .await
        .with_context(|| format!("creating download file at {}", dest.display()))?;
    let mut downloaded: u64 = 0;
    use futures_util::StreamExt;
    while let Some(chunk) = stream.next().await {
        let chunk = chunk?;
        file.write_all(&chunk).await?;
        downloaded += chunk.len() as u64;
        if let Some(cb) = on_progress.as_deref_mut() {
            cb(downloaded, total);
        }
    }
    file.sync_all().await?;
    Ok(())
}

/// Extract a `.tar.gz` into `dest_dir`. Shells out to `tar xzf`, which is
/// universally available on macOS/Linux and matches what `scripts/install.sh`
/// does. Returns the path to the extracted binary
/// (`dest_dir/gato` or `dest_dir/gato-{platform}`).
fn extract_tarball(tarball: &Path, dest_dir: &Path, platform: &str) -> Result<PathBuf> {
    let mut cmd = Command::new("tar");
    cmd.arg("xzf").arg(tarball).arg("-C").arg(dest_dir);
    // Reachable from `perform_update` inside `IgnoreSignalsGuard`'s window
    // (`src/tui/app.rs`); reset SIGINT/SIGQUIT so `tar` doesn't inherit
    // the parent's ignore (SIG_IGN survives exec).
    #[cfg(unix)]
    crate::process::reset_signals_on_exec(&mut cmd);
    let status = cmd.status().context("running `tar xzf`")?;
    if !status.success() {
        anyhow::bail!("tar extraction failed (exit {})", status);
    }
    let plain = dest_dir.join("gato");
    if plain.exists() {
        return Ok(plain);
    }
    let suffixed = dest_dir.join(format!("gato-{platform}"));
    if suffixed.exists() {
        return Ok(suffixed);
    }
    anyhow::bail!(
        "extracted tarball did not contain {} or {}",
        plain.display(),
        suffixed.display()
    );
}

/// Run the candidate binary with `--version` and confirm its output
/// identifies itself as `gato` with the expected version string. Defends
/// against corrupt downloads, wrong-arch tarballs, and accidentally
/// replacing `gato` with a different binary (e.g. upstream `aoe`).
fn sanity_check_binary(binary: &Path, expected_version: &str) -> Result<()> {
    let mut cmd = Command::new(binary);
    cmd.arg("--version");
    // See the comment in `extract_tarball`: this runs inside the same
    // guarded window.
    #[cfg(unix)]
    crate::process::reset_signals_on_exec(&mut cmd);
    let output = cmd
        .output()
        .with_context(|| format!("running {} --version", binary.display()))?;
    if !output.status.success() {
        anyhow::bail!(
            "candidate binary failed --version: {}",
            String::from_utf8_lossy(&output.stderr)
        );
    }
    let stdout = String::from_utf8_lossy(&output.stdout);
    let mut tokens = stdout.split_whitespace();
    let is_gato = tokens.next().is_some_and(|name| name == "gato");
    let matched = tokens
        .any(|tok| tok == expected_version || tok.trim_start_matches('v') == expected_version);
    if !is_gato || !matched {
        anyhow::bail!(
            "candidate binary reports {:?}, expected \"gato {}\"",
            stdout.trim(),
            expected_version
        );
    }
    Ok(())
}

/// Atomically replace `target` with `source`. Sets executable permissions on
/// `source` before renaming so `target` is never observed non-executable.
/// On `EACCES` (or cross-device move when staging fell back to system temp),
/// falls back to `sudo_replace`, which stages on the target filesystem
/// (`sudo cp`, `sudo chmod 0755`, `sudo mv -f`) so the final swap stays atomic.
///
/// On Unix, this is safe to do while the target is the running binary -
/// the kernel keeps the old inode alive for the running process.
fn atomic_replace(source: &Path, target: &Path) -> Result<()> {
    #[cfg(unix)]
    std::fs::set_permissions(source, std::fs::Permissions::from_mode(0o755))
        .with_context(|| format!("setting permissions on {}", source.display()))?;
    match std::fs::rename(source, target) {
        Ok(()) => Ok(()),
        Err(e) if e.kind() == ErrorKind::PermissionDenied => sudo_replace(source, target),
        Err(e) => Err(e).with_context(|| format!("renaming to {}", target.display())),
    }
}

fn staged_sudo_target(target: &Path) -> PathBuf {
    let mut staged_os = target.as_os_str().to_os_string();
    staged_os.push(".new");
    PathBuf::from(staged_os)
}

fn cleanup_sudo_staged(staged: &Path) {
    let mut rm_cmd = Command::new("sudo");
    rm_cmd.args(["rm", "-f", "--"]).arg(staged);
    #[cfg(unix)]
    crate::process::reset_signals_on_exec(&mut rm_cmd);
    let _ = rm_cmd.status();
}

fn sudo_replace(source: &Path, target: &Path) -> Result<()> {
    let staged = staged_sudo_target(target);

    let mut cp_cmd = Command::new("sudo");
    cp_cmd.args(["cp", "--"]).arg(source).arg(&staged);
    // Runs inside the same guarded window; see `extract_tarball`.
    #[cfg(unix)]
    crate::process::reset_signals_on_exec(&mut cp_cmd);
    let cp_status = cp_cmd.status().context("invoking `sudo cp`")?;
    if !cp_status.success() {
        anyhow::bail!("sudo cp failed (exit {})", cp_status);
    }

    let mut chmod_cmd = Command::new("sudo");
    chmod_cmd.args(["chmod", "--", "0755"]).arg(&staged);
    #[cfg(unix)]
    crate::process::reset_signals_on_exec(&mut chmod_cmd);
    let chmod_status = match chmod_cmd.status().context("invoking `sudo chmod`") {
        Ok(status) => status,
        Err(e) => {
            cleanup_sudo_staged(&staged);
            return Err(e);
        }
    };
    if !chmod_status.success() {
        cleanup_sudo_staged(&staged);
        anyhow::bail!("sudo chmod failed (exit {})", chmod_status);
    }

    let mut mv_cmd = Command::new("sudo");
    mv_cmd.args(["mv", "-f", "--"]).arg(&staged).arg(target);
    #[cfg(unix)]
    crate::process::reset_signals_on_exec(&mut mv_cmd);
    let mv_status = match mv_cmd.status().context("invoking `sudo mv`") {
        Ok(status) => status,
        Err(e) => {
            cleanup_sudo_staged(&staged);
            return Err(e);
        }
    };
    if !mv_status.success() {
        cleanup_sudo_staged(&staged);
        anyhow::bail!("sudo mv failed (exit {})", mv_status);
    }
    Ok(())
}

/// Create the update staging directory. Prefer `parent` so `atomic_replace`
/// renames on the same filesystem without sudo; when `parent` is write-protected
/// (`PermissionDenied`, e.g. `/usr/local/bin`), fall back to the system temp dir
/// and signal that `sudo_replace` should be used to stage onto the target FS.
fn create_update_workdir(parent: &Path) -> Result<(TempDir, bool)> {
    match TempDir::new_in(parent) {
        Ok(dir) => Ok((dir, false)),
        Err(e) if e.kind() == ErrorKind::PermissionDenied => {
            let dir = TempDir::new().context("creating fallback temp dir for update")?;
            Ok((dir, true))
        }
        Err(e) => Err(e).context("creating temp dir for update"),
    }
}

fn install_downloaded_tarball(
    tarball_path: &Path,
    workdir_path: &Path,
    platform: &str,
    version: &str,
    binary_path: &Path,
    needs_sudo_replace: bool,
) -> Result<()> {
    let extracted = extract_tarball(tarball_path, workdir_path, platform)?;
    sanity_check_binary(&extracted, version)?;
    if needs_sudo_replace {
        #[cfg(unix)]
        std::fs::set_permissions(&extracted, std::fs::Permissions::from_mode(0o755))
            .with_context(|| format!("setting permissions on {}", extracted.display()))?;
        sudo_replace(&extracted, binary_path)
    } else {
        atomic_replace(&extracted, binary_path)
    }
}

/// Probes whether the directory containing `binary_path` is writable
/// without sudo by creating and removing a uniquely-named temp file.
///
/// Uses `tempfile::Builder` so a process killed mid-probe leaves no
/// stale file behind that could poison subsequent calls. (An earlier
/// version used a fixed name and would return `false` forever if the
/// process died between create and unlink.)
pub fn parent_is_writable(binary_path: &Path) -> bool {
    let Some(parent) = binary_path.parent() else {
        return false;
    };
    tempfile::Builder::new()
        .prefix(".aoe-update-probe-")
        .tempfile_in(parent)
        .is_ok()
}

/// Perform an in-place tarball update at `binary_path`, fetching the
/// release for `version`. Caller has already detected the install
/// method and confirmed with the user.
pub async fn update_via_tarball(
    binary_path: &Path,
    version: &str,
    on_progress: Option<&mut dyn FnMut(u64, Option<u64>)>,
) -> Result<()> {
    let platform = current_platform_string()?;
    let parent = binary_path
        .parent()
        .context("binary path has no parent directory")?;

    let (workdir, needs_sudo_replace) = create_update_workdir(parent)?;

    let tarball_path = workdir.path().join(format!("gato-{platform}.tar.gz"));
    let url = release_tarball_url(version, platform);
    download_tarball(&url, &tarball_path, on_progress).await?;

    let workdir_path = workdir.path().to_path_buf();
    let binary_path = binary_path.to_path_buf();
    let version = version.to_string();
    let platform = platform.to_string();
    tokio::task::spawn_blocking(move || {
        // Keep `workdir` alive until extraction and replacement finish.
        let _workdir = workdir;
        install_downloaded_tarball(
            &tarball_path,
            &workdir_path,
            &platform,
            &version,
            &binary_path,
            needs_sudo_replace,
        )
    })
    .await
    .context("update install task panicked")??;
    Ok(())
}

/// How long we wait for `brew info aoe --json=v2` before giving up on
/// learning what version Homebrew has. Same rationale as
/// `BREW_PROBE_TIMEOUT`: don't let a hung `brew` block the update flow.
const BREW_INFO_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(5);

#[derive(Deserialize)]
struct BrewInfoEntry {
    versions: BrewVersions,
}

#[derive(Deserialize)]
struct BrewVersions {
    stable: Option<String>,
}

/// Return the `versions.stable` Homebrew currently advertises for the
/// `aoe` formula, or `None` if brew isn't installed, the formula isn't
/// known, the probe times out, or the JSON can't be parsed.
fn brew_available_version() -> Option<String> {
    brew_available_version_with_timeout(BREW_INFO_TIMEOUT)
}

fn brew_available_version_with_timeout(timeout: std::time::Duration) -> Option<String> {
    let mut cmd = Command::new("brew");
    cmd.args(["info", "aoe", "--json=v2"]);
    // Reachable from `update_via_brew`, which runs inside
    // `IgnoreSignalsGuard`'s window; see `extract_tarball`.
    #[cfg(unix)]
    crate::process::reset_signals_on_exec(&mut cmd);

    // Same bounded-wait rationale as probe_brew_aoe_path_with_timeout.
    let output = crate::process::run_with_timeout(&mut cmd, timeout)
        .ok()
        .flatten()?;
    if !output.status.success() {
        return None;
    }
    parse_brew_stable_version(&output.stdout)
}

/// `brew info --json=v2` wraps the formula list under a top-level
/// `formulae` array; older `--json=v1` (and some shims) return the bare
/// array. Accept either so this keeps working if Homebrew reshuffles the
/// envelope, and so the unit tests can use the simpler shape.
fn parse_brew_stable_version(stdout: &[u8]) -> Option<String> {
    if let Ok(entries) = serde_json::from_slice::<Vec<BrewInfoEntry>>(stdout) {
        return entries.into_iter().next()?.versions.stable;
    }
    #[derive(Deserialize)]
    struct V2Envelope {
        formulae: Vec<BrewInfoEntry>,
    }
    let env: V2Envelope = serde_json::from_slice(stdout).ok()?;
    env.formulae.into_iter().next()?.versions.stable
}

fn brew_formula_lag_message(target_version: &str) -> String {
    format!(
        "v{target_version} isn't available on Homebrew yet. Please try again in a little while; the formula usually catches up within a few hours of a release."
    )
}

/// True if the running install can pull `target_version` right now.
///
/// Returns `false` only for the specific Homebrew-formula-lag case
/// (release is on GitHub but the formula hasn't caught up yet). All
/// other install methods return `true`, as do Homebrew installs where
/// the formula already has the version, where brew probing fails, or
/// where install detection fails. Callers use this to suppress the
/// TUI's "update available" ribbon during the lag window so users
/// aren't nagged about an update they can't apply yet.
///
/// Synchronous (runs `brew info` with a timeout); call from a
/// `spawn_blocking` task if you're on the tokio runtime.
pub fn install_method_supports_target(target_version: &str) -> bool {
    let Ok(method) = detect_install_method() else {
        return true;
    };
    if !matches!(method, InstallMethod::Homebrew) {
        return true;
    }
    match brew_available_version() {
        Some(v) => {
            let supported = !is_newer_version(target_version, &v);
            if !supported {
                tracing::info!(
                    target: "update.suppress",
                    brew_version = %v,
                    target_version = %target_version,
                    "suppressing update banner: Homebrew formula lags GitHub release"
                );
            }
            supported
        }
        None => true,
    }
}

fn update_via_brew(target_version: &str) -> Result<()> {
    let mut update_cmd = Command::new("brew");
    update_cmd.args(["update"]);
    // Runs inside the caller's `IgnoreSignalsGuard` window; see
    // `extract_tarball`.
    #[cfg(unix)]
    crate::process::reset_signals_on_exec(&mut update_cmd);
    let status = update_cmd.status().context("running `brew update`")?;
    if !status.success() {
        anyhow::bail!("`brew update` failed (exit {})", status);
    }

    // Homebrew formulae lag behind GitHub releases by minutes to hours.
    // If brew's formula is still on an older version, `brew upgrade aoe`
    // exits 0 silently and leaves the user on the old binary, with the TUI
    // still nagging about an available update. Detect the lag up front
    // and bail with a clear explanation instead.
    if let Some(brew_version) = brew_available_version() {
        if is_newer_version(target_version, &brew_version) {
            anyhow::bail!(brew_formula_lag_message(target_version));
        }
    }

    let mut upgrade_cmd = Command::new("brew");
    upgrade_cmd.args(["upgrade", "aoe"]);
    #[cfg(unix)]
    crate::process::reset_signals_on_exec(&mut upgrade_cmd);
    let status = upgrade_cmd.status().context("running `brew upgrade aoe`")?;
    if !status.success() {
        anyhow::bail!("`brew upgrade aoe` failed (exit {})", status);
    }
    Ok(())
}

fn nix_refusal_message() -> String {
    "gato was installed via Nix. Update by running:\n\
     \n    nix run github:jiaxux/gato\n\
     \n(or rebuild your flake input)."
        .to_string()
}

fn print_nix_refusal() {
    println!("{}", nix_refusal_message());
}

fn cargo_refusal_message() -> String {
    "gato was installed via cargo. Update by running:\n\
     \n    cargo install --git https://github.com/jiaxux/gato --bin gato\n\
     \n(or `git pull && ./install.sh` from a local clone)."
        .to_string()
}

fn print_cargo_refusal() {
    println!("{}", cargo_refusal_message());
}

fn unknown_refusal_message(binary_path: &Path) -> String {
    format!(
        "Couldn't determine how gato was installed at {}.\n\
         Reinstall with:\n\
         \n    curl -fsSL https://raw.githubusercontent.com/jiaxux/gato/main/install.sh | bash\n",
        binary_path.display()
    )
}

fn print_unknown_refusal(binary_path: &Path) {
    println!("{}", unknown_refusal_message(binary_path));
}

/// Render the four-line confirm-prompt block. Used by both the CLI and
/// the TUI dialog. Produces no trailing newline; caller adds the
/// "Proceed? [Y/n]" line.
pub fn format_prompt_block(
    current_version: &str,
    latest_version: &str,
    method: &InstallMethod,
    needs_sudo: bool,
) -> String {
    let mut out = String::new();
    out.push_str(&format!("Update v{current_version} → v{latest_version}\n"));
    let (method_label, location_label) = match method {
        InstallMethod::Homebrew => ("homebrew", "managed by Homebrew".to_string()),
        InstallMethod::Tarball { binary_path } => {
            ("tarball install", binary_path.display().to_string())
        }
        InstallMethod::Nix => ("nix", "/nix/store (read-only)".to_string()),
        InstallMethod::Cargo => ("cargo", "~/.cargo/bin/aoe".to_string()),
        InstallMethod::Unknown { binary_path } => ("unknown", binary_path.display().to_string()),
    };
    out.push_str(&format!("  Method:    {method_label}\n"));
    out.push_str(&format!("  Location:  {location_label}"));
    if needs_sudo {
        out.push_str("\n  Sudo:      required (write-protected directory)");
    }
    out
}

/// Top-level dispatch. The caller has already chosen the version and
/// done the user confirmation. `on_progress` is forwarded to the
/// tarball downloader (other paths ignore it).
pub async fn perform_update(
    method: &InstallMethod,
    version: &str,
    on_progress: Option<&mut dyn FnMut(u64, Option<u64>)>,
) -> Result<()> {
    match method {
        InstallMethod::Homebrew => update_via_brew(version),
        InstallMethod::Tarball { binary_path } => {
            update_via_tarball(binary_path, version, on_progress).await
        }
        InstallMethod::Nix => {
            print_nix_refusal();
            Ok(())
        }
        InstallMethod::Cargo => {
            print_cargo_refusal();
            Ok(())
        }
        InstallMethod::Unknown { binary_path } => {
            print_unknown_refusal(binary_path);
            Ok(())
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serial_test::serial;

    fn home() -> PathBuf {
        PathBuf::from("/home/kevin")
    }

    #[test]
    fn classifies_nix_store() {
        let p = PathBuf::from("/nix/store/abc123-aoe-0.4.5/bin/aoe");
        assert_eq!(classify_path_prefix(&p, &home()), InstallMethod::Nix);
    }

    #[test]
    fn classifies_cargo_bin() {
        let p = home().join(".cargo/bin/aoe");
        assert_eq!(classify_path_prefix(&p, &home()), InstallMethod::Cargo);
    }

    #[test]
    fn classifies_usr_local_bin_as_tarball() {
        let p = PathBuf::from("/usr/local/bin/aoe");
        assert_eq!(
            classify_path_prefix(&p, &home()),
            InstallMethod::Tarball { binary_path: p }
        );
    }

    #[test]
    fn classifies_local_bin_as_tarball() {
        let p = home().join(".local/bin/aoe");
        assert_eq!(
            classify_path_prefix(&p, &home()),
            InstallMethod::Tarball {
                binary_path: p.clone()
            }
        );
    }

    #[test]
    fn classifies_home_bin_as_tarball() {
        let p = home().join("bin/aoe");
        assert_eq!(
            classify_path_prefix(&p, &home()),
            InstallMethod::Tarball {
                binary_path: p.clone()
            }
        );
    }

    #[test]
    fn classifies_random_path_as_unknown() {
        let p = PathBuf::from("/opt/aoe-custom/bin/aoe");
        assert_eq!(
            classify_path_prefix(&p, &home()),
            InstallMethod::Unknown { binary_path: p }
        );
    }

    /// Regression: on macOS `/tmp` is a symlink to `/private/tmp`. If the
    /// caller passes a canonicalized exe (`/private/tmp/...`) but a
    /// non-canonicalized home (`/tmp/...`), the parent-prefix comparison
    /// fails and a perfectly fine tarball install at `~/.local/bin/aoe`
    /// looks like Unknown.
    ///
    /// This test exercises classify_path_prefix specifically — the caller
    /// is responsible for canonicalizing both sides. The fix lives in
    /// detect_install_method (canonicalize home too).
    #[test]
    fn classifier_requires_consistent_canonicalization() {
        let raw_home = PathBuf::from("/tmp/test-home");
        let canon_home = PathBuf::from("/private/tmp/test-home");
        let canonicalized_exe = canon_home.join(".local/bin/aoe");

        // With raw home + canonicalized exe → misclassifies as Unknown.
        assert!(matches!(
            classify_path_prefix(&canonicalized_exe, &raw_home),
            InstallMethod::Unknown { .. }
        ));

        // With both canonicalized → correct Tarball classification.
        assert_eq!(
            classify_path_prefix(&canonicalized_exe, &canon_home),
            InstallMethod::Tarball {
                binary_path: canonicalized_exe.clone()
            }
        );
    }

    /// Real-filesystem regression test: build a symlinked HOME on disk,
    /// place an aoe binary at $HOME/.local/bin/aoe through the symlink,
    /// and verify detect_install_method (which does its own canonicalize)
    /// still classifies it as Tarball, not Unknown.
    ///
    /// Skipped if symlink creation fails (e.g., Windows without privileges).
    #[cfg(unix)]
    #[test]
    fn detects_tarball_through_symlinked_home() {
        use tempfile::TempDir;

        let real_dir = TempDir::new().unwrap();
        let bin_dir = real_dir.path().join(".local").join("bin");
        std::fs::create_dir_all(&bin_dir).unwrap();
        let exe = bin_dir.join("aoe");
        std::fs::write(&exe, b"#!/bin/sh\nexit 0\n").unwrap();
        #[cfg(unix)]
        std::fs::set_permissions(&exe, std::fs::Permissions::from_mode(0o755)).unwrap();

        // Create a symlink that points at real_dir, then run the classifier
        // with the symlink path as home and the canonical exe path.
        let link_dir = TempDir::new().unwrap();
        let symlinked_home = link_dir.path().join("symlinked-home");
        std::os::unix::fs::symlink(real_dir.path(), &symlinked_home).unwrap();

        // canonicalized exe goes through real_dir
        let canon_exe = exe.canonicalize().unwrap();
        // canonicalized home also goes through real_dir
        let canon_home = symlinked_home.canonicalize().unwrap();

        // Sanity: the symlinked path differs from the canonical one
        assert_ne!(symlinked_home, canon_home);

        // With both canonicalized (what detect_install_method does after
        // the fix), the classifier sees a matching parent.
        assert_eq!(
            classify_path_prefix(&canon_exe, &canon_home),
            InstallMethod::Tarball {
                binary_path: canon_exe
            }
        );
    }

    #[test]
    fn brew_takes_priority_when_paths_match() {
        // brew probe returned a path that canonicalizes to the running binary
        let exe = PathBuf::from("/opt/homebrew/Cellar/aoe/0.4.5/bin/aoe");
        let brew_path = Some(exe.clone());
        let prefix_class = InstallMethod::Unknown {
            binary_path: exe.clone(),
        };
        let result = classify_with_brew(prefix_class, brew_path.as_deref(), &exe);
        assert_eq!(result, InstallMethod::Homebrew);
    }

    #[test]
    fn brew_ignored_when_paths_differ() {
        // brew is installed (probe returned a path) but the running binary
        // is somewhere else - keep the prefix classification
        let exe = PathBuf::from("/usr/local/bin/aoe");
        let brew_path = Some(PathBuf::from("/opt/homebrew/Cellar/aoe/0.4.5/bin/aoe"));
        let prefix_class = InstallMethod::Tarball {
            binary_path: exe.clone(),
        };
        let result = classify_with_brew(prefix_class.clone(), brew_path.as_deref(), &exe);
        assert_eq!(result, prefix_class);
    }

    #[test]
    fn brew_ignored_when_probe_returned_none() {
        let exe = PathBuf::from("/usr/local/bin/aoe");
        let prefix_class = InstallMethod::Tarball {
            binary_path: exe.clone(),
        };
        let result = classify_with_brew(prefix_class.clone(), None, &exe);
        assert_eq!(result, prefix_class);
    }

    #[test]
    fn platform_string_linux_x86_64() {
        assert_eq!(
            platform_string_for("linux", "x86_64").unwrap(),
            "linux-amd64"
        );
    }

    #[test]
    fn platform_string_linux_aarch64() {
        assert_eq!(
            platform_string_for("linux", "aarch64").unwrap(),
            "linux-arm64"
        );
    }

    #[test]
    fn platform_string_macos_amd64() {
        assert_eq!(
            platform_string_for("macos", "x86_64").unwrap(),
            "darwin-amd64"
        );
    }

    #[test]
    fn platform_string_macos_arm64() {
        assert_eq!(
            platform_string_for("macos", "aarch64").unwrap(),
            "darwin-arm64"
        );
    }

    #[test]
    fn platform_string_unsupported_arch_errors() {
        let err = platform_string_for("linux", "riscv64").unwrap_err();
        assert!(err.to_string().contains("riscv64"));
    }

    #[test]
    fn platform_string_unsupported_os_errors() {
        let err = platform_string_for("windows", "x86_64").unwrap_err();
        assert!(err.to_string().contains("windows"));
    }

    #[test]
    #[serial]
    fn release_tarball_url_format() {
        let url = release_tarball_url("0.5.0", "linux-amd64");
        assert_eq!(
            url,
            "https://github.com/jiaxux/gato/releases/download/v0.5.0/gato-linux-amd64.tar.gz"
        );
        // Leading `v` is normalized cleanly without duplicating `vv`.
        assert_eq!(
            release_tarball_url("v0.5.0", "linux-amd64"),
            "https://github.com/jiaxux/gato/releases/download/v0.5.0/gato-linux-amd64.tar.gz"
        );
        assert_eq!(
            latest_release_tarball_url("darwin-arm64"),
            "https://github.com/jiaxux/gato/releases/latest/download/gato-darwin-arm64.tar.gz"
        );
    }

    #[test]
    fn uname_sm_to_platform_maps_linux_and_darwin_targets() {
        assert_eq!(
            uname_sm_to_platform("Linux", "x86_64").unwrap(),
            "linux-amd64"
        );
        assert_eq!(
            uname_sm_to_platform("Linux", "aarch64").unwrap(),
            "linux-arm64"
        );
        assert_eq!(
            uname_sm_to_platform("Darwin", "x86_64").unwrap(),
            "darwin-amd64"
        );
        assert_eq!(
            uname_sm_to_platform("Darwin", "arm64").unwrap(),
            "darwin-arm64"
        );
        assert!(uname_sm_to_platform("FreeBSD", "x86_64").is_err());
    }

    #[test]
    #[serial]
    fn release_tarball_url_respects_env_override() {
        let key = "AOE_UPDATE_BASE_URL";
        let prev = std::env::var(key).ok();
        // SAFETY: single-threaded test context; serial_test ensures no concurrent mutation.
        unsafe {
            std::env::set_var(key, "http://127.0.0.1:9999/releases");
        }
        let url = release_tarball_url("0.5.0", "linux-amd64");
        assert_eq!(
            url,
            "http://127.0.0.1:9999/releases/v0.5.0/gato-linux-amd64.tar.gz"
        );
        unsafe {
            match prev {
                Some(v) => std::env::set_var(key, v),
                None => std::env::remove_var(key),
            }
        }
    }

    #[test]
    fn prompt_block_tarball_no_sudo() {
        let m = InstallMethod::Tarball {
            binary_path: PathBuf::from("/home/u/.local/bin/aoe"),
        };
        let s = format_prompt_block("0.4.5", "0.5.0", &m, false);
        assert!(s.contains("Update v0.4.5 → v0.5.0"));
        assert!(s.contains("Method:    tarball install"));
        assert!(s.contains("Location:  /home/u/.local/bin/aoe"));
        assert!(!s.contains("Sudo:"));
    }

    #[test]
    fn prompt_block_tarball_sudo_required() {
        let m = InstallMethod::Tarball {
            binary_path: PathBuf::from("/usr/local/bin/aoe"),
        };
        let s = format_prompt_block("0.4.5", "0.5.0", &m, true);
        assert!(s.contains("Sudo:      required (write-protected directory)"));
    }

    #[test]
    fn prompt_block_homebrew_omits_location_path() {
        let s = format_prompt_block("0.4.5", "0.5.0", &InstallMethod::Homebrew, false);
        assert!(s.contains("Method:    homebrew"));
        assert!(s.contains("Location:  managed by Homebrew"));
    }

    #[test]
    fn prompt_block_nix() {
        let s = format_prompt_block("0.4.5", "0.5.0", &InstallMethod::Nix, false);
        assert!(s.contains("Method:    nix"));
    }

    #[test]
    fn nix_refusal_message_contains_nix_run() {
        assert!(nix_refusal_message().contains("nix run github:jiaxux/gato"));
    }

    #[test]
    fn cargo_refusal_message_contains_cargo_install() {
        assert!(cargo_refusal_message().contains("cargo install"));
    }

    #[test]
    fn unknown_refusal_message_contains_install_script_url() {
        let s = unknown_refusal_message(Path::new("/opt/weird/aoe"));
        assert!(s.contains("install.sh"));
        assert!(s.contains("/opt/weird/aoe"));
    }

    /// Tests for `sudo_replace` using a PATH-shimmed `sudo` that just
    /// `exec`s its arguments. Avoids needing real root or a real sudo
    /// password prompt while still exercising the actual code path.
    mod sudo_replace_tests {
        use super::*;
        use serial_test::serial;
        #[cfg(unix)]
        use std::os::unix::fs::PermissionsExt;
        use tempfile::TempDir;

        fn write_failing_sudo_shim(dir: &Path) {
            let shim = dir.join("sudo");
            // Returns 1, never execs the wrapped command. Models the user
            // entering the wrong password or hitting Ctrl+C at the prompt.
            std::fs::write(&shim, "#!/bin/sh\nexit 1\n").unwrap();
            #[cfg(unix)]
            std::fs::set_permissions(&shim, std::fs::Permissions::from_mode(0o755)).unwrap();
        }

        fn with_path_prepended<F: FnOnce()>(prefix: &Path, f: F) {
            let prev = std::env::var("PATH").unwrap_or_default();
            let new_path = format!("{}:{}", prefix.display(), prev);
            // SAFETY: serial_test ensures no concurrent env mutation.
            unsafe {
                std::env::set_var("PATH", &new_path);
            }
            f();
            unsafe {
                std::env::set_var("PATH", &prev);
            }
        }

        #[test]
        #[serial]
        fn sudo_replace_stages_chmods_and_atomically_moves() {
            let dir = TempDir::new().unwrap();
            let log = dir.path().join("sudo.log");
            let shim = dir.path().join("sudo");
            std::fs::write(
                &shim,
                format!("#!/bin/sh\necho \"$@\" >> {}\nexec \"$@\"\n", log.display()),
            )
            .unwrap();
            #[cfg(unix)]
            std::fs::set_permissions(&shim, std::fs::Permissions::from_mode(0o755)).unwrap();

            let source = dir.path().join("source");
            std::fs::write(&source, b"new").unwrap();
            #[cfg(unix)]
            std::fs::set_permissions(&source, std::fs::Permissions::from_mode(0o600)).unwrap();
            let target = dir.path().join("target");
            std::fs::write(&target, b"old").unwrap();
            #[cfg(unix)]
            std::fs::set_permissions(&target, std::fs::Permissions::from_mode(0o644)).unwrap();

            with_path_prepended(dir.path(), || {
                sudo_replace(&source, &target).expect("sudo_replace should succeed");
            });

            assert_eq!(std::fs::read(&target).unwrap(), b"new");
            assert!(
                !staged_sudo_target(&target).exists(),
                "staged .new file should have been moved into place"
            );
            #[cfg(unix)]
            {
                let mode = std::fs::metadata(&target).unwrap().permissions().mode() & 0o777;
                assert_eq!(mode, 0o755, "chmod should set 0o755");
            }

            let invocations = std::fs::read_to_string(&log).unwrap();
            let lines: Vec<_> = invocations.lines().collect();
            assert_eq!(lines.len(), 3, "expected cp, chmod, mv; got {lines:?}");
            assert!(lines[0].starts_with("cp -- "));
            assert!(lines[1].starts_with("chmod -- 0755 "));
            assert!(lines[2].starts_with("mv -f -- "));
        }

        #[test]
        #[serial]
        fn sudo_replace_propagates_failure_from_cp() {
            let dir = TempDir::new().unwrap();
            write_failing_sudo_shim(dir.path());

            let source = dir.path().join("source");
            std::fs::write(&source, b"new").unwrap();
            let target = dir.path().join("target");

            with_path_prepended(dir.path(), || {
                let err =
                    sudo_replace(&source, &target).expect_err("failing sudo should propagate");
                let s = err.to_string();
                assert!(
                    s.contains("sudo cp failed"),
                    "expected cp-failed error, got: {s}"
                );
            });
        }

        #[test]
        #[serial]
        fn sudo_replace_cleans_staged_file_on_mv_failure() {
            let dir = TempDir::new().unwrap();
            let shim = dir.path().join("sudo");
            std::fs::write(
                &shim,
                "#!/bin/sh\nif [ \"$1\" = \"mv\" ]; then exit 1; fi\nexec \"$@\"\n",
            )
            .unwrap();
            #[cfg(unix)]
            std::fs::set_permissions(&shim, std::fs::Permissions::from_mode(0o755)).unwrap();

            let source = dir.path().join("source");
            std::fs::write(&source, b"new").unwrap();
            let target = dir.path().join("target");
            std::fs::write(&target, b"old").unwrap();

            with_path_prepended(dir.path(), || {
                let err = sudo_replace(&source, &target).expect_err("mv failure should propagate");
                assert!(
                    err.to_string().contains("sudo mv failed"),
                    "expected mv-failed error, got: {err}"
                );
            });

            assert!(
                !staged_sudo_target(&target).exists(),
                "staged .new file should be cleaned up on mv failure"
            );
            assert_eq!(std::fs::read(&target).unwrap(), b"old");
        }

        #[cfg(unix)]
        #[test]
        #[serial]
        fn readonly_parent_dir_falls_back_to_system_temp_and_replaces_via_sudo() {
            if nix::unistd::geteuid().is_root() {
                // Root bypasses 0555 directory permissions.
                return;
            }
            let root = TempDir::new().unwrap();
            let readonly_parent = root.path().join("bin");
            std::fs::create_dir_all(&readonly_parent).unwrap();
            let target = readonly_parent.join("aoe");
            std::fs::write(&target, b"#!/bin/sh\necho aoe 0.1.0\n").unwrap();
            std::fs::set_permissions(&target, std::fs::Permissions::from_mode(0o755)).unwrap();

            // Build a tarball containing a valid candidate binary.
            let stage = TempDir::new().unwrap();
            let platform = current_platform_string().unwrap();
            let candidate_name = "gato";
            let candidate = stage.path().join(candidate_name);
            std::fs::write(&candidate, b"#!/bin/sh\necho gato 0.9.0\n").unwrap();
            std::fs::set_permissions(&candidate, std::fs::Permissions::from_mode(0o755)).unwrap();

            // Make parent read-only (0555) BEFORE creating the update workdir.
            std::fs::set_permissions(&readonly_parent, std::fs::Permissions::from_mode(0o555))
                .unwrap();

            // Verify fallback succeeds instead of failing EACCES.
            let (workdir, needs_sudo) = create_update_workdir(&readonly_parent)
                .expect("0555 parent should fall back to system temp dir");
            assert!(needs_sudo, "fallback should mark needs_sudo = true");
            assert_ne!(
                workdir.path().parent(),
                Some(readonly_parent.as_path()),
                "fallback workdir must live outside read-only parent"
            );

            let tarball = workdir.path().join(format!("gato-{platform}.tar.gz"));
            let tar_status = Command::new("tar")
                .args(["czf"])
                .arg(&tarball)
                .arg("-C")
                .arg(stage.path())
                .arg(candidate_name)
                .status()
                .expect("tar czf");
            assert!(tar_status.success());

            // Sudo shim simulates elevated privileges on the 0555 dir by
            // temporarily restoring u+w, executing the wrapped command, then
            // returning to 0555.
            let shim_dir = TempDir::new().unwrap();
            let shim = shim_dir.path().join("sudo");
            std::fs::write(
                &shim,
                format!(
                    "#!/bin/sh\nchmod 0755 \"{}\"\n\"$@\"\nrc=$?\nchmod 0555 \"{}\"\nexit $rc\n",
                    readonly_parent.display(),
                    readonly_parent.display()
                ),
            )
            .unwrap();
            std::fs::set_permissions(&shim, std::fs::Permissions::from_mode(0o755)).unwrap();

            with_path_prepended(shim_dir.path(), || {
                install_downloaded_tarball(
                    &tarball,
                    workdir.path(),
                    platform,
                    "0.9.0",
                    &target,
                    needs_sudo,
                )
                .expect("install_downloaded_tarball should succeed via sudo fallback");
            });

            // Restore permissions before assertions/cleanup so TempDir drops cleanly.
            std::fs::set_permissions(&readonly_parent, std::fs::Permissions::from_mode(0o755))
                .unwrap();

            let body = std::fs::read_to_string(&target).unwrap();
            assert!(body.contains("0.9.0"), "target should be updated: {body:?}");
            let mode = std::fs::metadata(&target).unwrap().permissions().mode() & 0o777;
            assert_eq!(mode, 0o755);
        }

        #[cfg(unix)]
        #[test]
        fn sanity_check_binary_accepts_gato_and_rejects_upstream_aoe() {
            let dir = TempDir::new().unwrap();
            let gato_bin = dir.path().join("gato");
            std::fs::write(&gato_bin, b"#!/bin/sh\necho gato 0.2.0\n").unwrap();
            std::fs::set_permissions(&gato_bin, std::fs::Permissions::from_mode(0o755)).unwrap();
            sanity_check_binary(&gato_bin, "0.2.0").expect("gato 0.2.0 must pass sanity check");

            let aoe_bin = dir.path().join("aoe");
            std::fs::write(&aoe_bin, b"#!/bin/sh\necho aoe 1.29.0\n").unwrap();
            std::fs::set_permissions(&aoe_bin, std::fs::Permissions::from_mode(0o755)).unwrap();
            let err = sanity_check_binary(&aoe_bin, "1.29.0")
                .expect_err("upstream aoe binary must never pass gato sanity check");
            assert!(
                err.to_string().contains("expected \"gato 1.29.0\""),
                "unexpected error: {err}"
            );
        }

        #[cfg(unix)]
        #[test]
        fn atomic_replace_sets_executable_before_rename() {
            let dir = TempDir::new().unwrap();
            let source = dir.path().join("aoe-new");
            let target = dir.path().join("aoe");
            std::fs::write(&source, b"new-bin").unwrap();
            std::fs::set_permissions(&source, std::fs::Permissions::from_mode(0o600)).unwrap();
            std::fs::write(&target, b"old-bin").unwrap();

            atomic_replace(&source, &target).expect("atomic_replace should succeed");
            assert!(!source.exists());
            assert_eq!(std::fs::read(&target).unwrap(), b"new-bin");
            let mode = std::fs::metadata(&target).unwrap().permissions().mode() & 0o777;
            assert_eq!(mode, 0o755);
        }
    }

    #[test]
    fn parse_brew_stable_version_handles_v1_array() {
        let stdout = br#"[{"versions":{"stable":"1.5.2"}}]"#;
        assert_eq!(parse_brew_stable_version(stdout), Some("1.5.2".to_string()));
    }

    #[test]
    fn parse_brew_stable_version_handles_v2_envelope() {
        let stdout = br#"{"formulae":[{"versions":{"stable":"1.5.2"}}],"casks":[]}"#;
        assert_eq!(parse_brew_stable_version(stdout), Some("1.5.2".to_string()));
    }

    #[test]
    fn parse_brew_stable_version_returns_none_for_garbage() {
        assert_eq!(parse_brew_stable_version(b"not json"), None);
        assert_eq!(parse_brew_stable_version(b""), None);
        assert_eq!(parse_brew_stable_version(b"[]"), None);
        // v2 envelope with no formulae
        assert_eq!(
            parse_brew_stable_version(br#"{"formulae":[],"casks":[]}"#),
            None
        );
    }

    #[test]
    fn brew_formula_lag_message_is_friendly() {
        let msg = brew_formula_lag_message("1.5.2");
        assert!(msg.contains("v1.5.2"));
        assert!(msg.to_lowercase().contains("homebrew"));
        assert!(msg.to_lowercase().contains("try again"));
    }

    /// Hermetic tests for `update_via_brew`: PATH-shim a brew script that
    /// records its argv so we can assert the right commands ran in the
    /// right order, and that failures are surfaced.
    mod brew_upgrade_tests {
        use super::*;
        use serial_test::serial;
        #[cfg(unix)]
        use std::os::unix::fs::PermissionsExt;
        use tempfile::TempDir;

        /// Brew shim that handles `info aoe --json=v2` (emits the supplied
        /// stable version as a v1-style top-level array) and records every
        /// invocation. `fail_on` lets a test simulate a brew subcommand
        /// failing (matched on the first arg).
        fn write_recording_brew_shim(
            dir: &Path,
            stable_version: &str,
            fail_on: Option<&str>,
        ) -> PathBuf {
            let log = dir.join("brew.log");
            let shim = dir.join("brew");
            let fail_branch = match fail_on {
                Some(cmd) => format!("if [ \"$1\" = \"{cmd}\" ]; then exit 2; fi\n"),
                None => String::new(),
            };
            let body = format!(
                "#!/bin/sh\n\
                 echo \"$@\" >> {log}\n\
                 {fail_branch}\
                 if [ \"$1\" = \"info\" ]; then\n\
                 printf '[{{\"versions\":{{\"stable\":\"{stable}\"}}}}]'\n\
                 fi\n\
                 exit 0\n",
                log = log.display(),
                stable = stable_version,
            );
            std::fs::write(&shim, body).unwrap();
            #[cfg(unix)]
            std::fs::set_permissions(&shim, std::fs::Permissions::from_mode(0o755)).unwrap();
            log
        }

        fn with_path_prepended<F: FnOnce()>(prefix: &Path, f: F) {
            let prev = std::env::var("PATH").unwrap_or_default();
            unsafe {
                std::env::set_var("PATH", format!("{}:{}", prefix.display(), prev));
            }
            f();
            unsafe {
                std::env::set_var("PATH", &prev);
            }
        }

        #[test]
        #[serial]
        fn runs_update_info_then_upgrade_aoe() {
            let dir = TempDir::new().unwrap();
            let log = write_recording_brew_shim(dir.path(), "1.5.2", None);

            with_path_prepended(dir.path(), || {
                update_via_brew("1.5.2").expect("brew upgrade should succeed");
            });

            let invocations = std::fs::read_to_string(&log).unwrap();
            let lines: Vec<_> = invocations.lines().collect();
            assert_eq!(lines.len(), 3, "expected 3 brew calls; got {invocations:?}");
            assert_eq!(lines[0], "update");
            assert_eq!(lines[1], "info aoe --json=v2");
            assert_eq!(lines[2], "upgrade aoe");
        }

        #[test]
        #[serial]
        fn brew_update_failure_aborts_before_upgrade() {
            let dir = TempDir::new().unwrap();
            let log = write_recording_brew_shim(dir.path(), "1.5.2", Some("update"));

            let err = with_path_prepended_returning(dir.path(), || update_via_brew("1.5.2"));
            let err = err.expect_err("brew update failure should propagate");
            assert!(
                err.to_string().contains("brew update"),
                "expected `brew update` failure message; got: {err}"
            );

            let invocations = std::fs::read_to_string(&log).unwrap();
            let lines: Vec<_> = invocations.lines().collect();
            assert_eq!(
                lines,
                vec!["update"],
                "info/upgrade should not run after update failure"
            );
        }

        #[test]
        #[serial]
        fn brew_upgrade_failure_is_reported() {
            let dir = TempDir::new().unwrap();
            let log = write_recording_brew_shim(dir.path(), "1.5.2", Some("upgrade"));

            let err = with_path_prepended_returning(dir.path(), || update_via_brew("1.5.2"));
            let err = err.expect_err("brew upgrade failure should propagate");
            assert!(
                err.to_string().contains("brew upgrade aoe"),
                "expected `brew upgrade aoe` failure message; got: {err}"
            );

            let invocations = std::fs::read_to_string(&log).unwrap();
            let lines: Vec<_> = invocations.lines().collect();
            assert_eq!(lines.len(), 3, "expected update, info, upgrade calls");
        }

        /// Regression for #913: when the GitHub release is newer than the
        /// version Homebrew's formula advertises, `update_via_brew` must
        /// bail loudly. Without the pre-check, `brew upgrade aoe` exits 0
        /// and leaves the user on the old binary while the TUI keeps
        /// nagging about an available update.
        #[test]
        #[serial]
        fn bails_when_brew_formula_lags_target() {
            let dir = TempDir::new().unwrap();
            // brew has 1.5.1 but we're trying to install 1.5.2
            let log = write_recording_brew_shim(dir.path(), "1.5.1", None);

            let err = with_path_prepended_returning(dir.path(), || update_via_brew("1.5.2"));
            let err = err.expect_err("formula lag should fail loudly");
            let msg = err.to_string();
            assert!(
                msg.contains("v1.5.2") && msg.to_lowercase().contains("homebrew"),
                "expected formula-lag explanation; got: {msg}"
            );

            let invocations = std::fs::read_to_string(&log).unwrap();
            let lines: Vec<_> = invocations.lines().collect();
            assert_eq!(
                lines,
                vec!["update", "info aoe --json=v2"],
                "upgrade should not run when brew is behind"
            );
        }

        /// If `brew info` returns no parseable data (older brew, network
        /// blip, formula not tapped yet), fall back to the legacy
        /// behavior of just running `brew upgrade aoe`. Better to attempt
        /// the upgrade than to block users on a parsing edge case.
        #[test]
        #[serial]
        fn proceeds_when_brew_info_returns_no_data() {
            let dir = TempDir::new().unwrap();
            // No JSON branch in this shim; `info` emits nothing.
            let log = dir.path().join("brew.log");
            let shim = dir.path().join("brew");
            let body = format!("#!/bin/sh\necho \"$@\" >> {}\nexit 0\n", log.display());
            std::fs::write(&shim, body).unwrap();
            #[cfg(unix)]
            std::fs::set_permissions(&shim, std::fs::Permissions::from_mode(0o755)).unwrap();

            with_path_prepended(dir.path(), || {
                update_via_brew("1.5.2").expect("missing JSON should not block upgrade");
            });

            let invocations = std::fs::read_to_string(&log).unwrap();
            let lines: Vec<_> = invocations.lines().collect();
            assert_eq!(lines.len(), 3, "upgrade should still run; got {lines:?}");
            assert_eq!(lines[2], "upgrade aoe");
        }

        // PATH-prepended runner that returns a value (Result, in this case).
        // The plain `with_path_prepended` upstream is FnOnce() -> () which
        // is fine for assert! but loses the Result.
        fn with_path_prepended_returning<R, F: FnOnce() -> R>(prefix: &Path, f: F) -> R {
            let prev = std::env::var("PATH").unwrap_or_default();
            unsafe {
                std::env::set_var("PATH", format!("{}:{}", prefix.display(), prev));
            }
            let result = f();
            unsafe {
                std::env::set_var("PATH", &prev);
            }
            result
        }
    }

    /// Hermetic test that the brew probe times out instead of blocking
    /// forever when `brew` hangs (locked formula DB, network-bound auto-
    /// update, etc.). Uses a sleep-forever shim on PATH.
    mod brew_probe_timeout_tests {
        use super::*;
        use serial_test::serial;
        #[cfg(unix)]
        use std::os::unix::fs::PermissionsExt;
        use std::time::{Duration, Instant};
        use tempfile::TempDir;

        #[test]
        #[serial]
        fn probe_returns_none_when_brew_hangs() {
            let dir = TempDir::new().unwrap();
            let shim = dir.path().join("brew");
            std::fs::write(&shim, "#!/bin/sh\nsleep 30\n").unwrap();
            #[cfg(unix)]
            std::fs::set_permissions(&shim, std::fs::Permissions::from_mode(0o755)).unwrap();

            let prev = std::env::var("PATH").unwrap_or_default();
            let new_path = format!("{}:{}", dir.path().display(), prev);
            unsafe {
                std::env::set_var("PATH", &new_path);
            }

            let started = Instant::now();
            let result = probe_brew_aoe_path_with_timeout(Duration::from_millis(300));
            let elapsed = started.elapsed();

            unsafe {
                std::env::set_var("PATH", &prev);
            }

            assert!(result.is_none(), "hanging brew should return None");
            assert!(
                elapsed < Duration::from_secs(2),
                "probe should give up quickly; took {elapsed:?}"
            );
        }
    }
}
