//! Fetching an external plugin into a staging tree, ready to be moved into
//! place by [`crate::plugin::install`].
//!
//! Two source kinds, selected by [`PluginSource`]:
//!
//! - A GitHub repo is `git clone`d (shallow when possible), the requested ref
//!   is checked out, and the exact commit is resolved for the lockfile. The
//!   `.git` directory is stripped; the working tree is the plugin.
//! - A local directory is copied verbatim (minus `.git`).
//!
//! If the manifest declares a `release-binary` runtime, the matching release
//! asset for the host platform is downloaded from the repo's GitHub releases
//! and unpacked into the tree. The worker is not launched here; that is #2095.
//! A local source never fetches a release: its binary must already be present.

use std::io::Read;
use std::path::{Component, Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::Duration;

use anyhow::{anyhow, bail, Context, Result};
use gato_plugin_api::{PluginManifest, RuntimeSpec};

use crate::github::{GitHubClient, GitHubClientConfig, GitHubError, DEFAULT_USER_AGENT};

use super::source::PluginSource;

/// Timeout for git subprocesses spawned during plugin fetch / update check.
const GIT_TIMEOUT: Duration = Duration::from_secs(300);
/// Maximum compressed bytes accepted when downloading a plugin release asset.
const MAX_ASSET_DOWNLOAD_BYTES: u64 = 256 * 1024 * 1024;
/// Maximum decompressed bytes accepted when unpacking a `.tar.gz` plugin asset.
const MAX_ASSET_DECOMPRESSED_BYTES: u64 = 512 * 1024 * 1024;
/// Maximum number of entries allowed inside a plugin release asset archive.
const MAX_ASSET_ARCHIVE_ENTRIES: usize = 4096;
/// Cap upfront `Vec::with_capacity` per archive entry to prevent OOM on forged headers.
const MAX_INITIAL_ENTRY_ALLOC: usize = 1024 * 1024;

/// Build an unauthenticated [`GitHubClient`] pointed at `AOE_UPDATE_API_BASE`
/// (or `https://api.github.com`). Shared by `fetch`, `discover`, and `changelog`.
pub(super) fn github_client(timeout: Duration) -> std::result::Result<GitHubClient, GitHubError> {
    GitHubClient::unauthenticated(GitHubClientConfig {
        api_base: github_api_base(),
        user_agent: DEFAULT_USER_AGENT.to_string(),
        timeout,
    })
}

/// A plugin fetched into a staging tree, not yet installed.
pub struct FetchedPlugin {
    /// Keeps the staging directory alive until the tree is moved into place.
    _staging: tempfile::TempDir,
    /// The plugin tree to move to `<app_dir>/plugins/<id>/`.
    pub tree: PathBuf,
    pub manifest: PluginManifest,
    /// Raw `aoe-plugin.toml` bytes, for hashing the grant against.
    pub manifest_bytes: Vec<u8>,
    /// `sha256:<hex>` over the source tree, computed before any release-binary
    /// is injected so it matches an author's `aoe plugin hash` of the checkout.
    pub tree_hash: String,
    pub source: PluginSource,
    pub requested_ref: Option<String>,
    pub resolved_commit: Option<String>,
    pub release_tag: Option<String>,
    pub asset_name: Option<String>,
    pub asset_sha256: Option<String>,
}

/// Fetch a plugin from its source into a staging tree.
pub async fn fetch(source: &PluginSource) -> Result<FetchedPlugin> {
    let plugins_root = super::plugins_dir()?;
    std::fs::create_dir_all(&plugins_root)
        .with_context(|| format!("creating {}", plugins_root.display()))?;
    // Stage under the plugins dir so the final rename into place is same-filesystem.
    let staging = tempfile::Builder::new()
        .prefix(".staging-")
        .tempdir_in(&plugins_root)
        .context("creating plugin staging dir")?;
    let tree = staging.path().join("tree");

    let (requested_ref, resolved_commit) = match source {
        PluginSource::Github { reference, .. } => {
            let url = source
                .github_clone_url()
                .expect("github source yields a clone url");
            let reference = reference.clone();
            let tree_clone = tree.clone();
            let sha = tokio::task::spawn_blocking(move || {
                git_clone_checkout(&url, reference.as_deref(), &tree_clone)
            })
            .await
            .context("git clone task panicked")??;
            (source.reference().map(String::from), Some(sha))
        }
        PluginSource::Local(path) => {
            if !path.is_dir() {
                bail!("local plugin source {} is not a directory", path.display());
            }
            copy_tree(path, &tree)?;
            (None, None)
        }
    };

    let (manifest, manifest_bytes) = read_manifest(&tree)?;

    // The reserved build-output dir is excluded from the tree hash, so a source
    // that ships it could hide files from the pin. It must only ever be created
    // by build steps, never committed; refuse a source tree that contains it.
    if tree.join(super::integrity::BUILD_OUTPUT_DIR).exists() {
        bail!(
            "plugin source ships the reserved build-output directory {:?}; it must only be produced by build steps, not committed",
            super::integrity::BUILD_OUTPUT_DIR
        );
    }

    // Hash the source tree before any release-binary is injected below, so the
    // value matches `aoe plugin hash` run on the author's checkout (which has
    // no downloaded worker) and can be checked against the featured pin.
    let tree_hash = super::integrity::tree_hash(&tree)?;

    let mut release_tag = None;
    let mut asset_name = None;
    let mut asset_sha256 = None;
    if let Some(RuntimeSpec::ReleaseBinary { asset, bin }) = &manifest.runtime {
        match source {
            PluginSource::Github { .. } => {
                let (tag, name, sha) = download_release_binary(
                    source,
                    &manifest,
                    asset,
                    bin.as_deref(),
                    &tree,
                    requested_ref.as_deref(),
                )
                .await?;
                release_tag = Some(tag);
                asset_name = Some(name);
                asset_sha256 = Some(sha);
            }
            PluginSource::Local(_) => {
                // A local source ships its binary in the directory already; there
                // is no release to pull from.
            }
        }
    }

    Ok(FetchedPlugin {
        _staging: staging,
        tree,
        manifest,
        manifest_bytes,
        tree_hash,
        source: source.clone(),
        requested_ref,
        resolved_commit,
        release_tag,
        asset_name,
        asset_sha256,
    })
}

fn read_manifest(tree: &Path) -> Result<(PluginManifest, Vec<u8>)> {
    let path = tree.join("aoe-plugin.toml");
    let bytes = match std::fs::read(&path) {
        Ok(bytes) => bytes,
        // Discovery filters most of these out, but it fails open when the raw
        // CDN is unreachable, so this stays the authoritative answer and leads
        // with the likely cause rather than a staging path. Scoped to a real
        // absence: a permission error or a directory at that path is an I/O
        // problem, not a repo that turned out to be an Age of Empires mod.
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => bail!(
            "no aoe-plugin.toml at {}; this repository is not an installable plugin. \
             The GitHub `aoe-plugin` topic is also used by unrelated Age of Empires projects.",
            path.display()
        ),
        Err(e) => return Err(e).with_context(|| format!("reading {}", path.display())),
    };
    let text = std::str::from_utf8(&bytes).context("aoe-plugin.toml is not valid UTF-8")?;
    let manifest = PluginManifest::from_toml_str(text).map_err(|e| anyhow!("{e}"))?;
    Ok((manifest, bytes))
}

/// Run `git` with the given args under a process-group timeout, returning
/// trimmed stdout. Redacts any embedded URL credentials before surfacing errors.
fn run_git(args: &[&str], cwd: Option<&Path>) -> Result<String> {
    let mut cmd = Command::new("git");
    cmd.args(args).stdin(Stdio::null());
    if let Some(dir) = cwd {
        cmd.current_dir(dir);
    }
    let redacted_args = || {
        args.iter()
            .map(|a| crate::git::redact_url_credentials(a))
            .collect::<Vec<_>>()
            .join(" ")
    };
    let output = crate::process::run_with_timeout_process_group(&mut cmd, GIT_TIMEOUT)
        .map_err(|e| anyhow!("failed to run git (is it installed and on PATH?): {e}"))?
        .ok_or_else(|| {
            anyhow!(
                "git {} timed out after {}s",
                redacted_args(),
                GIT_TIMEOUT.as_secs()
            )
        })?;
    if !output.status.success() {
        let stderr =
            crate::git::redact_url_credentials(String::from_utf8_lossy(&output.stderr).trim());
        bail!("git {} failed: {stderr}", redacted_args());
    }
    Ok(String::from_utf8_lossy(&output.stdout).trim().to_string())
}

/// Resolve the commit a GitHub source's ref currently points at, without
/// cloning, via `git ls-remote`. `reference` of `None` means the remote `HEAD`.
/// Used by the update check to tell whether a newer commit exists.
///
/// A `reference` that is already a full commit sha is returned as-is: `ls-remote`
/// cannot resolve a bare sha, and a commit-pinned install can never be outdated.
/// For a branch or tag, an annotated tag's peeled (`^{}`) target is preferred so
/// the result is the commit the install would actually check out.
pub fn ls_remote(url: &str, reference: Option<&str>) -> Result<String> {
    if let Some(r) = reference {
        if is_full_commit_sha(r) {
            return Ok(r.to_ascii_lowercase());
        }
    }
    let target = reference.unwrap_or("HEAD");
    if target.starts_with('-') {
        bail!("invalid git ref {target:?}");
    }
    // An annotated tag's peeled `^{}` commit is only emitted when the refspec
    // asks for it; without it ls-remote returns the tag object, which never
    // equals the commit the install checked out (a phantom "update available",
    // #2646). Request both so parse_ls_remote can prefer the peeled commit. A
    // branch or HEAD has no `^{}` to match, so the extra pattern is a no-op.
    let peeled = format!("{target}^{{}}");
    let out = run_git(&["ls-remote", "--", url, target, &peeled], None)?;
    parse_ls_remote(&out, target)
}

/// The tag of the repo's latest stable GitHub release, or `None` when the repo
/// has published no release. `GET /releases/latest` already excludes prereleases
/// and drafts, so this is the stable channel; a 404 (no releases) maps to `None`
/// while any other API error propagates. Used by the default install path
/// (no `@ref`) and the rolling update check.
pub async fn latest_release_tag(owner: &str, repo: &str) -> Result<Option<String>> {
    let client = github_client(Duration::from_secs(60))?;
    match client.latest_release(owner, repo).await {
        Ok(release) => Ok(Some(release.tag_name)),
        Err(GitHubError::NotFound { .. }) => Ok(None),
        Err(e) => Err(e.into()),
    }
}

fn is_full_commit_sha(s: &str) -> bool {
    s.len() == 40 && s.bytes().all(|b| b.is_ascii_hexdigit())
}

/// Pick the resolved commit from `git ls-remote` output (`<sha>\t<ref>` lines),
/// preferring an annotated tag's peeled `^{}` target over the tag object itself.
fn parse_ls_remote(out: &str, target: &str) -> Result<String> {
    let mut first = None;
    for line in out.lines() {
        let Some((sha, name)) = line.split_once('\t') else {
            continue;
        };
        if name.ends_with("^{}") {
            return Ok(sha.trim().to_string());
        }
        first.get_or_insert_with(|| sha.trim().to_string());
    }
    first.ok_or_else(|| anyhow!("ref {target:?} not found on the remote"))
}

fn path_arg(path: &Path) -> Result<&str> {
    path.to_str()
        .ok_or_else(|| anyhow!("non-UTF-8 path: {}", path.display()))
}

/// Clone `url` into `dest`, check out `reference` (if any), strip `.git`, and
/// return the resolved commit. A shallow clone of the ref is tried first; an
/// arbitrary commit ref falls back to a full clone plus checkout.
fn git_clone_checkout(url: &str, reference: Option<&str>, dest: &Path) -> Result<String> {
    if let Some(reference) = reference {
        if reference.starts_with('-') {
            bail!("invalid git ref {reference:?}");
        }
    }
    let dest_str = path_arg(dest)?;

    // `core.autocrlf=false` keeps the checkout byte-for-byte as committed, so
    // the tree hash is the same on every platform; without it a Windows clone
    // would rewrite line endings and never match a pin generated on Linux.
    let shallow = match reference {
        Some(reference) => run_git(
            &[
                "-c",
                "core.autocrlf=false",
                "clone",
                "--depth",
                "1",
                "--branch",
                reference,
                "--",
                url,
                dest_str,
            ],
            None,
        )
        .is_ok(),
        None => run_git(
            &[
                "-c",
                "core.autocrlf=false",
                "clone",
                "--depth",
                "1",
                "--",
                url,
                dest_str,
            ],
            None,
        )
        .is_ok(),
    };

    if !shallow {
        // A partial clone may have created dest; clear it before retrying.
        let _ = std::fs::remove_dir_all(dest);
        run_git(
            &["-c", "core.autocrlf=false", "clone", "--", url, dest_str],
            None,
        )?;
        if let Some(reference) = reference {
            // `reference` was already rejected if leading-`-`; trailing `--`
            // keeps git from interpreting it as a pathspec.
            run_git(
                &[
                    "-c",
                    "advice.detachedHead=false",
                    "checkout",
                    reference,
                    "--",
                ],
                Some(dest),
            )?;
        }
    }

    let sha = run_git(&["rev-parse", "HEAD"], Some(dest))?;
    // The plugin is the working tree, not a git checkout; drop the history.
    let _ = std::fs::remove_dir_all(dest.join(".git"));
    Ok(sha)
}

/// Recursively copy `src` into `dst`, skipping root-level `.git` and rejecting
/// symlinks and non-regular files.
///
/// A symlink is a hard error rather than a silent skip: `integrity::tree_hash`
/// also rejects symlinks, so skipping one here would make the install-time hash
/// disagree with the `aoe plugin hash` an author runs on the same directory
/// (and following one risks escaping the tree).
fn copy_tree(src: &Path, dst: &Path) -> Result<()> {
    copy_tree_inner(src, dst, true)
}

fn copy_tree_inner(src: &Path, dst: &Path, is_root: bool) -> Result<()> {
    std::fs::create_dir_all(dst).with_context(|| format!("creating {}", dst.display()))?;
    for entry in std::fs::read_dir(src).with_context(|| format!("reading {}", src.display()))? {
        let entry = entry?;
        let name = entry.file_name();
        if is_root && name == ".git" {
            continue;
        }
        let file_type = entry.file_type()?;
        let from = entry.path();
        let to = dst.join(&name);
        if file_type.is_symlink() {
            bail!(
                "plugin source contains a symlink ({}); symlinks are not allowed",
                from.display()
            );
        } else if file_type.is_dir() {
            copy_tree_inner(&from, &to, false)?;
        } else if file_type.is_file() {
            std::fs::copy(&from, &to)
                .with_context(|| format!("copying {} to {}", from.display(), to.display()))?;
        } else {
            bail!(
                "plugin source contains a non-regular file ({}); only regular files are allowed",
                from.display()
            );
        }
    }
    Ok(())
}

pub(super) fn github_api_base() -> String {
    std::env::var("AOE_UPDATE_API_BASE")
        .unwrap_or_else(|_| crate::github::DEFAULT_GITHUB_API_BASE.to_string())
}

/// Resolve the release for the host platform, download the matching asset, and
/// unpack it into `tree`. Returns `(release_tag, asset_name, asset_sha256)`.
async fn download_release_binary(
    source: &PluginSource,
    manifest: &PluginManifest,
    asset_template: &str,
    bin: Option<&str>,
    tree: &Path,
    requested_ref: Option<&str>,
) -> Result<(String, String, String)> {
    let (owner, repo) = match source {
        PluginSource::Github { owner, repo, .. } => (owner.as_str(), repo.as_str()),
        PluginSource::Local(_) => bail!("a release-binary worker requires a GitHub source"),
    };

    let client = github_client(Duration::from_secs(60))?;

    let release = match requested_ref {
        Some(tag) => client
            .release_by_tag(owner, repo, tag)
            .await
            .with_context(|| format!("no release tagged {tag:?} for {owner}/{repo}"))?,
        None => client
            .latest_release(owner, repo)
            .await
            .with_context(|| format!("no latest release for {owner}/{repo}"))?,
    };

    let wanted = render_asset_template(asset_template, &manifest.version);
    let asset = release
        .assets
        .iter()
        .find(|a| a.name == wanted)
        .ok_or_else(|| {
            let available: Vec<&str> = release.assets.iter().map(|a| a.name.as_str()).collect();
            anyhow!(
                "release {} has no asset {wanted:?} for this platform; available: [{}]",
                release.tag_name,
                available.join(", ")
            )
        })?;

    let bytes = http_get_bytes(&asset.browser_download_url).await?;
    let sha = format!("sha256:{}", crate::checkpoints::sha256_hex(&bytes));
    install_asset_into(tree, &asset.name, bin, &bytes)?;
    Ok((release.tag_name.clone(), asset.name.clone(), sha))
}

/// Substitute the platform tokens in an asset name template. Supported:
/// `${os}` (e.g. `linux`, `macos`), `${arch}` (e.g. `x86_64`, `aarch64`), and
/// `${version}` (the manifest version).
fn render_asset_template(template: &str, version: &str) -> String {
    template
        .replace("${os}", std::env::consts::OS)
        .replace("${arch}", std::env::consts::ARCH)
        .replace("${version}", version)
}

async fn http_get_bytes(url: &str) -> Result<Vec<u8>> {
    let client = reqwest::Client::builder()
        .user_agent(DEFAULT_USER_AGENT)
        .timeout(Duration::from_secs(300))
        .build()?;
    let mut response = client.get(url).send().await?;
    let status = response.status();
    if !status.is_success() {
        bail!("downloading {url} failed: HTTP {status}");
    }
    if let Some(len) = response.content_length() {
        if len > MAX_ASSET_DOWNLOAD_BYTES {
            bail!(
                "plugin asset {url} exceeds maximum download size ({len} > {MAX_ASSET_DOWNLOAD_BYTES} bytes)"
            );
        }
    }
    let initial_cap = response
        .content_length()
        .map(|len| len.min(MAX_INITIAL_ENTRY_ALLOC as u64) as usize)
        .unwrap_or(0);
    let mut buf = Vec::with_capacity(initial_cap);
    while let Some(chunk) = response.chunk().await? {
        if (buf.len() as u64).saturating_add(chunk.len() as u64) > MAX_ASSET_DOWNLOAD_BYTES {
            bail!(
                "plugin asset {url} exceeds maximum download size ({MAX_ASSET_DOWNLOAD_BYTES} bytes)"
            );
        }
        buf.extend_from_slice(&chunk);
    }
    Ok(buf)
}

/// Ensure every existing path component between `tree` and `dest` is a real
/// directory (not a symlink) so writing or creating parents inside `tree` can
/// never escape the staging tree.
fn ensure_no_symlink_components(tree: &Path, dest: &Path) -> Result<()> {
    let rel = dest
        .strip_prefix(tree)
        .map_err(|_| anyhow!("path {} escapes plugin tree", dest.display()))?;
    let mut cur = tree.to_path_buf();
    for comp in rel.components() {
        match comp {
            Component::Normal(c) => cur.push(c),
            Component::CurDir => continue,
            _ => bail!("unsafe component in plugin path {}", dest.display()),
        }
        if let Ok(meta) = std::fs::symlink_metadata(&cur) {
            if meta.file_type().is_symlink() {
                bail!("refusing to write through symlink {}", cur.display());
            }
        }
    }
    Ok(())
}

/// Normalize a relative path inside a plugin tree into forward-slash normal
/// components, rejecting empty paths, absolute paths, and `..`.
fn normalized_tree_components(rel: &Path) -> Result<PathBuf> {
    let mut out = PathBuf::new();
    for comp in rel.components() {
        match comp {
            Component::Normal(c) => out.push(c),
            Component::CurDir => {}
            _ => bail!(
                "plugin path {:?} must be a relative path inside the plugin (no absolute path or `..`)",
                rel.display()
            ),
        }
    }
    Ok(out)
}

/// Place a downloaded asset into the plugin tree. A `.tar.gz` archive is
/// unpacked manually (rejecting symlinks, hardlinks, non-regular files, path
/// escapes, and overwrites of `aoe-plugin.toml` or pre-existing files) and
/// `bin` (required) names the executable within; any other asset is treated as
/// a raw binary written as `bin` (or the asset name). The result is made
/// executable.
fn install_asset_into(
    tree: &Path,
    asset_name: &str,
    bin: Option<&str>,
    bytes: &[u8],
) -> Result<()> {
    if asset_name.ends_with(".tar.gz") || asset_name.ends_with(".tgz") {
        let bin_rel =
            bin.ok_or_else(|| anyhow!("a release-binary archive asset must set `bin`"))?;
        let decoder = flate2::read::GzDecoder::new(bytes).take(MAX_ASSET_DECOMPRESSED_BYTES + 1);
        let mut archive = tar::Archive::new(decoder);
        let mut entry_count = 0usize;
        let mut total_extracted = 0u64;

        for entry in archive
            .entries()
            .with_context(|| format!("unpacking {asset_name}"))?
        {
            entry_count += 1;
            if entry_count > MAX_ASSET_ARCHIVE_ENTRIES {
                bail!("plugin asset {asset_name} exceeds {MAX_ASSET_ARCHIVE_ENTRIES} entries");
            }
            let entry = entry.with_context(|| format!("reading entry in {asset_name}"))?;
            let entry_type = entry.header().entry_type();
            if !entry_type.is_file() && !entry_type.is_dir() {
                bail!(
                    "plugin asset {asset_name} contains disallowed non-regular entry ({entry_type:?})"
                );
            }
            let raw_path = entry
                .path()
                .with_context(|| format!("invalid entry path in {asset_name}"))?
                .into_owned();
            let norm = normalized_tree_components(&raw_path)?;
            if norm.as_os_str().is_empty() {
                if entry_type.is_dir() {
                    continue;
                }
                bail!("plugin asset {asset_name} contains empty file path");
            }
            if norm == Path::new("aoe-plugin.toml") {
                bail!("plugin asset {asset_name} may not overwrite aoe-plugin.toml");
            }
            let dest = tree.join(&norm);
            ensure_no_symlink_components(tree, &dest)?;

            if entry_type.is_dir() {
                std::fs::create_dir_all(&dest)
                    .with_context(|| format!("creating {}", dest.display()))?;
                continue;
            }

            let declared = entry
                .header()
                .size()
                .with_context(|| format!("invalid entry size in {asset_name}"))?;
            total_extracted = total_extracted.saturating_add(declared);
            if total_extracted > MAX_ASSET_DECOMPRESSED_BYTES {
                bail!(
                    "plugin asset {asset_name} expands beyond {MAX_ASSET_DECOMPRESSED_BYTES} bytes"
                );
            }
            if let Some(parent) = dest.parent() {
                std::fs::create_dir_all(parent)
                    .with_context(|| format!("creating {}", parent.display()))?;
                ensure_no_symlink_components(tree, parent)?;
            }
            if std::fs::symlink_metadata(&dest).is_ok() {
                bail!(
                    "plugin asset {asset_name} refuses to overwrite existing path {}",
                    norm.display()
                );
            }
            #[cfg(unix)]
            let mode = entry.header().mode().unwrap_or(0o644);
            let mut contents =
                Vec::with_capacity(declared.min(MAX_INITIAL_ENTRY_ALLOC as u64) as usize);
            entry
                .take(declared.saturating_add(1))
                .read_to_end(&mut contents)
                .with_context(|| format!("reading {} from {asset_name}", norm.display()))?;
            if contents.len() as u64 != declared {
                bail!(
                    "plugin asset {asset_name} entry {} size does not match header",
                    norm.display()
                );
            }
            let mut out = std::fs::OpenOptions::new()
                .write(true)
                .create_new(true)
                .open(&dest)
                .with_context(|| format!("creating {}", dest.display()))?;
            std::io::Write::write_all(&mut out, &contents)
                .with_context(|| format!("writing {}", dest.display()))?;
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt;
                // Mask away setuid/setgid/sticky and world-write bits.
                let safe_mode = (mode & 0o755) | 0o600;
                std::fs::set_permissions(&dest, std::fs::Permissions::from_mode(safe_mode))
                    .with_context(|| format!("setting mode on {}", dest.display()))?;
            }
        }

        let mut limited = archive.into_inner();
        let mut drain = [0u8; 8192];
        while limited.limit() > 0 {
            match limited.read(&mut drain) {
                Ok(0) => break,
                Ok(_) => {}
                Err(e) => return Err(e.into()),
            }
        }
        if limited.limit() == 0 {
            bail!(
                "plugin asset {asset_name} decompressed stream exceeds {MAX_ASSET_DECOMPRESSED_BYTES} bytes"
            );
        }

        ensure_executable(&safe_tree_path(tree, bin_rel)?)
    } else {
        let name = bin.unwrap_or(asset_name);
        let path = safe_tree_path(tree, name)?;
        let norm = normalized_tree_components(Path::new(name))?;
        if norm == Path::new("aoe-plugin.toml") {
            bail!("plugin binary path may not overwrite aoe-plugin.toml");
        }
        ensure_no_symlink_components(tree, &path)?;
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent)
                .with_context(|| format!("creating {}", parent.display()))?;
            ensure_no_symlink_components(tree, parent)?;
        }
        if let Ok(meta) = std::fs::symlink_metadata(&path) {
            if meta.file_type().is_symlink() || !meta.is_file() {
                bail!("refusing to overwrite non-regular path {}", path.display());
            }
        }
        std::fs::write(&path, bytes).with_context(|| format!("writing {}", path.display()))?;
        ensure_executable(&path)
    }
}

/// Join a manifest-provided relative path onto the plugin tree, rejecting
/// anything that would escape it. `bin` is untrusted manifest input, so an
/// absolute path or a `..` component must not turn install into an arbitrary
/// write or chmod outside the staging dir.
fn safe_tree_path(tree: &Path, rel: &str) -> Result<PathBuf> {
    let norm = normalized_tree_components(Path::new(rel))?;
    if norm.as_os_str().is_empty() {
        bail!("plugin path {rel:?} must be a relative path inside the plugin (no absolute path or `..`)");
    }
    Ok(tree.join(norm))
}

#[cfg(unix)]
fn ensure_executable(path: &Path) -> Result<()> {
    use std::os::unix::fs::PermissionsExt;
    let meta = std::fs::symlink_metadata(path).map_err(|_| {
        anyhow!(
            "expected binary {} missing after extraction",
            path.display()
        )
    })?;
    if meta.file_type().is_symlink() || !meta.is_file() {
        bail!("expected binary {} is not a regular file", path.display());
    }
    let mut perms = meta.permissions();
    perms.set_mode((perms.mode() & 0o777) | 0o755);
    std::fs::set_permissions(path, perms)
        .with_context(|| format!("making {} executable", path.display()))
}

#[cfg(not(unix))]
fn ensure_executable(path: &Path) -> Result<()> {
    let meta = std::fs::symlink_metadata(path).map_err(|_| {
        anyhow!(
            "expected binary {} missing after extraction",
            path.display()
        )
    })?;
    if !meta.is_file() {
        bail!("expected binary {} is not a regular file", path.display());
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_ls_remote_prefers_peeled_tag() {
        let out = "1111111111111111111111111111111111111111\trefs/tags/v1\n\
                   2222222222222222222222222222222222222222\trefs/tags/v1^{}";
        assert_eq!(
            parse_ls_remote(out, "v1").unwrap(),
            "2222222222222222222222222222222222222222"
        );
    }

    #[test]
    fn parse_ls_remote_takes_first_when_unpeeled() {
        let out = "3333333333333333333333333333333333333333\tHEAD";
        assert_eq!(
            parse_ls_remote(out, "HEAD").unwrap(),
            "3333333333333333333333333333333333333333"
        );
    }

    #[test]
    fn parse_ls_remote_errors_when_empty() {
        assert!(parse_ls_remote("", "nope").is_err());
    }

    #[test]
    fn ls_remote_returns_pinned_sha_as_is() {
        let sha = "abcdef0123456789abcdef0123456789abcdef01";
        assert_eq!(ls_remote("unused://", Some(sha)).unwrap(), sha);
    }

    #[test]
    fn ls_remote_peels_annotated_tag_to_commit() {
        // `git ls-remote <url> v1` returns the annotated tag object, but the
        // install checks out the peeled commit. ls_remote must resolve to the
        // commit so the update check does not report a phantom update (#2646).
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path();
        let git = |args: &[&str]| {
            std::process::Command::new("git")
                .args(args)
                .current_dir(path)
                .env("GIT_AUTHOR_NAME", "t")
                .env("GIT_AUTHOR_EMAIL", "t@t")
                .env("GIT_COMMITTER_NAME", "t")
                .env("GIT_COMMITTER_EMAIL", "t@t")
                .output()
                .expect("run git")
        };
        // git absent: nothing to test, skip rather than fail.
        if !git(&["init", "-q"]).status.success() {
            return;
        }
        std::fs::write(path.join("f"), b"x").unwrap();
        git(&["add", "f"]);
        git(&["commit", "-qm", "c"]);
        git(&["tag", "-a", "v1", "-m", "release"]);

        let sha_of = |rev: &str| {
            String::from_utf8(git(&["rev-parse", rev]).stdout)
                .unwrap()
                .trim()
                .to_string()
        };
        let commit = sha_of("HEAD");
        let tag_object = sha_of("v1");
        // An annotated tag's object is distinct from the commit it points at;
        // without that, this test would not distinguish the bug from the fix.
        assert_ne!(
            commit, tag_object,
            "annotated tag object should differ from the commit"
        );

        let resolved = ls_remote(path.to_str().unwrap(), Some("v1")).unwrap();
        assert_eq!(
            resolved, commit,
            "ls_remote should return the peeled commit, not the tag object"
        );
        assert_ne!(resolved, tag_object);
    }

    #[test]
    fn renders_platform_tokens() {
        let rendered = render_asset_template("w-${os}-${arch}-${version}.tar.gz", "1.2.3");
        assert!(rendered.starts_with("w-"));
        assert!(rendered.ends_with("-1.2.3.tar.gz"));
        assert!(rendered.contains(std::env::consts::OS));
        assert!(rendered.contains(std::env::consts::ARCH));
    }

    #[test]
    fn safe_tree_path_rejects_escapes() {
        let tree = Path::new("/plugins/acme");
        assert!(safe_tree_path(tree, "bin/worker").is_ok());
        assert!(safe_tree_path(tree, "worker").is_ok());
        for bad in ["../../.bashrc", "/etc/passwd", "a/../../b", ""] {
            assert!(
                safe_tree_path(tree, bad).is_err(),
                "{bad} should be rejected"
            );
        }
    }

    #[test]
    fn raw_asset_is_written_executable() {
        let dir = tempfile::tempdir().unwrap();
        install_asset_into(dir.path(), "thing", Some("thing"), b"#!/bin/sh\n").unwrap();
        let path = dir.path().join("thing");
        assert!(path.exists());
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = std::fs::metadata(&path).unwrap().permissions().mode();
            assert!(mode & 0o111 != 0, "should be executable, mode {mode:o}");
        }
    }

    #[test]
    fn copy_tree_skips_git() {
        let src = tempfile::tempdir().unwrap();
        std::fs::write(src.path().join("aoe-plugin.toml"), b"x").unwrap();
        std::fs::create_dir(src.path().join(".git")).unwrap();
        std::fs::write(src.path().join(".git").join("config"), b"y").unwrap();
        let dst = tempfile::tempdir().unwrap();
        let into = dst.path().join("tree");
        copy_tree(src.path(), &into).unwrap();
        assert!(into.join("aoe-plugin.toml").exists());
        assert!(!into.join(".git").exists());
    }

    #[cfg(unix)]
    #[test]
    fn copy_tree_rejects_symlinks() {
        let src = tempfile::tempdir().unwrap();
        std::fs::write(src.path().join("real"), b"x").unwrap();
        std::os::unix::fs::symlink("real", src.path().join("link")).unwrap();
        let dst = tempfile::tempdir().unwrap();
        let err = copy_tree(src.path(), &dst.path().join("tree"))
            .unwrap_err()
            .to_string();
        assert!(err.contains("symlink"), "got: {err}");
    }

    fn build_tar_gz(
        add_entries: impl FnOnce(&mut tar::Builder<flate2::write::GzEncoder<Vec<u8>>>),
    ) -> Vec<u8> {
        let enc = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::default());
        let mut builder = tar::Builder::new(enc);
        add_entries(&mut builder);
        let enc = builder.into_inner().unwrap();
        enc.finish().unwrap()
    }

    #[test]
    fn install_asset_into_rejects_tar_symlink_and_manifest_overwrite() {
        // 1. Archive containing a symlink must be rejected.
        let symlink_tgz = build_tar_gz(|b| {
            let mut hdr = tar::Header::new_gnu();
            hdr.set_entry_type(tar::EntryType::Symlink);
            hdr.set_size(0);
            hdr.set_mode(0o777);
            hdr.set_cksum();
            b.append_link(&mut hdr, "bin/worker", "/etc/passwd")
                .unwrap();
        });
        let dir = tempfile::tempdir().unwrap();
        let err = install_asset_into(
            dir.path(),
            "worker.tar.gz",
            Some("bin/worker"),
            &symlink_tgz,
        )
        .unwrap_err()
        .to_string();
        assert!(err.contains("non-regular"), "got: {err}");

        // 2. Archive attempting to overwrite aoe-plugin.toml must be rejected.
        let overwrite_tgz = build_tar_gz(|b| {
            let data = b"evil manifest";
            let mut hdr = tar::Header::new_gnu();
            hdr.set_entry_type(tar::EntryType::Regular);
            hdr.set_size(data.len() as u64);
            hdr.set_mode(0o644);
            hdr.set_cksum();
            b.append_data(&mut hdr, "aoe-plugin.toml", &data[..])
                .unwrap();
        });
        let dir2 = tempfile::tempdir().unwrap();
        std::fs::write(dir2.path().join("aoe-plugin.toml"), b"original").unwrap();
        let err = install_asset_into(dir2.path(), "worker.tar.gz", Some("worker"), &overwrite_tgz)
            .unwrap_err()
            .to_string();
        assert!(err.contains("aoe-plugin.toml"), "got: {err}");
        assert_eq!(
            std::fs::read_to_string(dir2.path().join("aoe-plugin.toml")).unwrap(),
            "original"
        );
    }

    #[test]
    fn install_asset_into_creates_parent_dirs_for_nested_raw_binary() {
        let dir = tempfile::tempdir().unwrap();
        install_asset_into(dir.path(), "worker-raw", Some("bin/worker"), b"#!/bin/sh\n").unwrap();
        assert!(dir.path().join("bin/worker").is_file());
    }
}
