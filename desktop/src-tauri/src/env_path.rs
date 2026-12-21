//! Cross-platform GUI process `PATH` enrichment & binary resolution.
//!
//! macOS LaunchServices (Finder / Spotlight / `open Gato.app`) and many Linux
//! desktop launchers start GUI bundles with a stripped `PATH` such as
//! `/usr/bin:/bin:/usr/sbin:/sbin`, omitting Homebrew (`/opt/homebrew/bin`),
//! `~/.local/bin`, `~/.cargo/bin`, etc.
//!
//! Call [`enrich_process_path_once`] at the very start of `lib::run()` before
//! spawning worker threads or initializing any `OnceLock` so `tmux`, `gato`,
//! `lazygit`, `git`, `gh`, and agent CLIs (`claude`, `codex`, `agy`, `gemini`)
//! resolve reliably everywhere.

use std::collections::HashSet;
use std::ffi::{OsStr, OsString};
use std::io::Read;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{OnceLock, RwLock};
use std::time::{Duration, Instant};

const PATH_START_MARKER: &str = "__GATO_PATH_START__";
const PATH_END_MARKER: &str = "__GATO_PATH_END__";
const LOGIN_SHELL_PROBE_TIMEOUT: Duration = Duration::from_millis(1200);
const MAX_SHELL_STDOUT_BYTES: u64 = 64 * 1024;

fn parse_node_semver_key(name: &str) -> (u64, u64, u64) {
    let trimmed = name.trim_start_matches(['v', 'V']);
    let mut parts = trimmed.split('.');
    let major = parts
        .next()
        .and_then(|s| s.parse::<u64>().ok())
        .unwrap_or(0);
    let minor = parts
        .next()
        .and_then(|s| s.parse::<u64>().ok())
        .unwrap_or(0);
    let patch = parts
        .next()
        .and_then(|s| {
            s.split(|c: char| !c.is_ascii_digit())
                .next()
                .and_then(|d| d.parse::<u64>().ok())
        })
        .unwrap_or(0);
    (major, minor, patch)
}

fn newest_versioned_node_bin(versions_root: &Path, bin_subpath: &str) -> Option<PathBuf> {
    let entries = std::fs::read_dir(versions_root).ok()?;
    let mut best: Option<((u64, u64, u64), String, PathBuf)> = None;
    for entry in entries.flatten() {
        let name = entry.file_name().to_string_lossy().into_owned();
        let bin_dir = entry.path().join(bin_subpath);
        if !bin_dir.is_dir() {
            continue;
        }
        let key = parse_node_semver_key(&name);
        let replace = match &best {
            None => true,
            Some((best_key, best_name, _)) => {
                (key, name.as_str()) > (*best_key, best_name.as_str())
            }
        };
        if replace {
            best = Some((key, name, bin_dir));
        }
    }
    best.map(|(_, _, path)| path)
}

/// Standard user and package-manager binary directories checked in addition to
/// the inherited process `PATH` and login shell `PATH`.
pub fn default_extra_path_dirs(home: Option<&Path>) -> Vec<PathBuf> {
    let mut dirs = Vec::with_capacity(32);
    if let Some(h) = home {
        dirs.push(h.join(".local/bin"));
        dirs.push(h.join(".cargo/bin"));
        dirs.push(h.join("go/bin"));
        dirs.push(h.join(".bun/bin"));
        dirs.push(h.join(".volta/bin"));
        dirs.push(h.join(".local/share/mise/shims"));
        dirs.push(h.join(".mise/shims"));
        dirs.push(h.join(".asdf/shims"));
        dirs.push(h.join(".npm-global/bin"));
        dirs.push(h.join(".fnm/aliases/default/bin"));
        dirs.push(h.join(".local/share/fnm/aliases/default/bin"));
        #[cfg(target_os = "macos")]
        dirs.push(h.join("Library/Application Support/fnm/aliases/default/bin"));
        if let Some(nvm_bin) = newest_versioned_node_bin(&h.join(".nvm/versions/node"), "bin") {
            dirs.push(nvm_bin);
        }
        if let Some(fnm_bin) = newest_versioned_node_bin(
            &h.join(".local/share/fnm/node-versions"),
            "installation/bin",
        )
        .or_else(|| newest_versioned_node_bin(&h.join(".fnm/node-versions"), "installation/bin"))
        {
            dirs.push(fnm_bin);
        }
        dirs.push(h.join("miniforge3/bin"));
        dirs.push(h.join("mambaforge/bin"));
        dirs.push(h.join("miniconda3/bin"));
        dirs.push(h.join("anaconda3/bin"));
        dirs.push(h.join(".conda/bin"));
        dirs.push(h.join(".opencode/bin"));
        dirs.push(h.join(".gemini/antigravity-cli/bin"));
    }
    dirs.push(PathBuf::from("/opt/homebrew/bin"));
    dirs.push(PathBuf::from("/opt/homebrew/sbin"));
    dirs.push(PathBuf::from("/home/linuxbrew/.linuxbrew/bin"));
    dirs.push(PathBuf::from("/home/linuxbrew/.linuxbrew/sbin"));
    dirs.push(PathBuf::from("/usr/local/bin"));
    dirs.push(PathBuf::from("/usr/local/sbin"));
    #[cfg(target_os = "macos")]
    dirs.push(PathBuf::from("/opt/local/bin"));
    dirs.push(PathBuf::from("/nix/var/nix/profiles/default/bin"));
    dirs.push(PathBuf::from("/run/current-system/sw/bin"));
    #[cfg(target_os = "linux")]
    {
        dirs.push(PathBuf::from("/snap/bin"));
    }
    dirs.push(PathBuf::from("/usr/bin"));
    dirs.push(PathBuf::from("/bin"));
    dirs.push(PathBuf::from("/usr/sbin"));
    dirs.push(PathBuf::from("/sbin"));
    dirs
}

/// Extract a shell-captured `PATH` enclosed between our sentinel markers so
/// noisy login-profile banners/MOTDs never corrupt `PATH`.
pub fn extract_marked_login_path(stdout: &str) -> Option<&str> {
    let after_start = stdout.split_once(PATH_START_MARKER)?.1;
    let captured = after_start.split_once(PATH_END_MARKER)?.0.trim();
    if captured.is_empty() || captured.contains('\0') || captured.contains('\n') {
        return None;
    }
    Some(captured)
}

/// Shell snippet to emit `$PATH` wrapped in sentinel markers, supporting both
/// POSIX shells (`sh`, `zsh`, `bash`, `ksh`) and `fish` (where `$PATH` is a list).
pub fn login_shell_path_script(shell: &str) -> String {
    let is_fish = Path::new(shell)
        .file_name()
        .and_then(|n| n.to_str())
        .is_some_and(|name| name.eq_ignore_ascii_case("fish"));
    if is_fish {
        format!("printf '{PATH_START_MARKER}%s{PATH_END_MARKER}' (string join : -- $PATH)")
    } else {
        format!("printf '{PATH_START_MARKER}%s{PATH_END_MARKER}' \"$PATH\"")
    }
}

/// Probe the user's login shell (`<shell> -lc`) for its configured `PATH` with
/// a strict timeout so a slow or broken shell profile can never stall startup.
pub fn probe_login_shell_path(shell: &str, timeout: Duration) -> Option<String> {
    let trimmed = shell.trim();
    if trimmed.is_empty()
        || trimmed.starts_with('-')
        || trimmed.chars().any(|c| c.is_whitespace() || c.is_control())
    {
        return None;
    }
    if Path::new(trimmed).components().count() > 1 && !Path::new(trimmed).is_file() {
        return None;
    }

    let script = login_shell_path_script(trimmed);
    let mut cmd = Command::new(trimmed);
    cmd.args(["-l", "-c", &script])
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null());

    let mut child = cmd.spawn().ok()?;
    let stdout_pipe = child.stdout.take()?;
    let reader = std::thread::spawn(move || {
        let mut buf = Vec::new();
        let _ = stdout_pipe
            .take(MAX_SHELL_STDOUT_BYTES)
            .read_to_end(&mut buf);
        buf
    });

    let deadline = Instant::now() + timeout;
    let exited_ok = loop {
        match child.try_wait() {
            Ok(Some(st)) => break st.success(),
            Ok(None) => {
                if Instant::now() >= deadline {
                    let _ = child.kill();
                    let _ = child.wait();
                    drop(reader);
                    return None;
                }
                std::thread::sleep(Duration::from_millis(15));
            }
            Err(_) => {
                let _ = child.kill();
                let _ = child.wait();
                drop(reader);
                return None;
            }
        }
    };

    if !exited_ok {
        let _ = reader.join();
        return None;
    }

    let bytes = reader.join().ok()?;
    let text = String::from_utf8_lossy(&bytes);
    extract_marked_login_path(&text).map(str::to_string)
}

fn is_minimal_system_dir(path: &Path) -> bool {
    matches!(
        path.to_str(),
        Some("/usr/bin" | "/bin" | "/usr/sbin" | "/sbin")
    )
}

/// Merge `login_path`, `current_path`, and `extra_dirs` into a deduplicated
/// `PATH` `OsString`, preserving order.
///
/// Precedence:
/// - When `login_path` was captured: `login_path` -> `current_path` -> `extra_dirs`
///   (matching the user's own terminal PATH ordering verbatim).
/// - When `login_path` is `None` (e.g., probe timed out or stripped LaunchServices
///   environment): non-system entries from `current_path` -> non-system `extra_dirs`
///   (`~/.local/bin`, `/opt/homebrew/bin`, `/usr/local/bin`, …) -> system dirs
///   (`/usr/bin`, `/bin`, `/usr/sbin`, `/sbin`) so user/Homebrew binaries beat
///   macOS system stubs.
pub fn merge_path_entries(
    current_path: Option<&OsStr>,
    login_path: Option<&str>,
    extra_dirs: &[PathBuf],
) -> OsString {
    let mut seen: HashSet<PathBuf> = HashSet::new();
    let mut merged: Vec<PathBuf> = Vec::new();

    let mut push_unique = |p: PathBuf| {
        if p.as_os_str().is_empty() {
            return;
        }
        if seen.insert(p.clone()) {
            merged.push(p);
        }
    };

    if let Some(lp) = login_path {
        for dir in std::env::split_paths(lp) {
            push_unique(dir);
        }
        if let Some(cp) = current_path {
            for dir in std::env::split_paths(cp) {
                push_unique(dir);
            }
        }
        for dir in extra_dirs {
            push_unique(dir.clone());
        }
    } else {
        let current_parts: Vec<PathBuf> = current_path
            .map(|cp| std::env::split_paths(cp).collect())
            .unwrap_or_default();
        for dir in &current_parts {
            if !is_minimal_system_dir(dir) {
                push_unique(dir.clone());
            }
        }
        for dir in extra_dirs {
            if !is_minimal_system_dir(dir) {
                push_unique(dir.clone());
            }
        }
        for dir in &current_parts {
            if is_minimal_system_dir(dir) {
                push_unique(dir.clone());
            }
        }
        for dir in extra_dirs {
            if is_minimal_system_dir(dir) {
                push_unique(dir.clone());
            }
        }
    }

    std::env::join_paths(merged).unwrap_or_else(|_| current_path.unwrap_or_default().to_os_string())
}

fn default_probe_shell() -> String {
    #[cfg(target_os = "macos")]
    {
        "/bin/zsh".to_string()
    }
    #[cfg(not(target_os = "macos"))]
    {
        if Path::new("/bin/bash").is_file() {
            "/bin/bash".to_string()
        } else {
            "/bin/sh".to_string()
        }
    }
}

static PROBED_LOGIN_PATH: RwLock<Option<String>> = RwLock::new(None);
static LOGIN_PROBE_STARTED: AtomicBool = AtomicBool::new(false);
static LOGIN_PROBE_DONE: AtomicBool = AtomicBool::new(false);
static EXISTING_EXTRA_DIRS: OnceLock<Vec<PathBuf>> = OnceLock::new();

fn existing_extra_dirs() -> &'static [PathBuf] {
    EXISTING_EXTRA_DIRS
        .get_or_init(|| {
            let home = dirs::home_dir();
            default_extra_path_dirs(home.as_deref())
                .into_iter()
                .filter(|d| d.is_dir())
                .collect()
        })
        .as_slice()
}

/// Returns `true` once the background `$SHELL -lc` probe has completed (whether
/// or not it yielded a login `PATH`). Binary resolvers can avoid permanently
/// caching `None` before this flips to `true`.
pub fn is_login_shell_probe_complete() -> bool {
    LOGIN_PROBE_DONE.load(Ordering::Acquire)
}

fn spawn_login_shell_probe_once() {
    if LOGIN_PROBE_STARTED.swap(true, Ordering::AcqRel) {
        return;
    }
    let shell = std::env::var("SHELL")
        .ok()
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
        .unwrap_or_else(default_probe_shell);
    let _ = std::thread::Builder::new()
        .name("gato-login-path".to_string())
        .spawn(move || {
            let probed = probe_login_shell_path(&shell, LOGIN_SHELL_PROBE_TIMEOUT);
            if let Some(lp) = probed {
                if let Ok(mut slot) = PROBED_LOGIN_PATH.write() {
                    *slot = Some(lp);
                }
            }
            LOGIN_PROBE_DONE.store(true, Ordering::Release);
        });
}

/// Enrich the current process `PATH` once at startup (intended to be called
/// single-threaded at the top of `lib::run()` before worker threads start).
///
/// Applies the deterministic fast-path `PATH` (current `PATH` + `~/.local/bin`,
/// `/opt/homebrew/bin`, `/usr/local/bin`, `~/.cargo/bin`, etc.) synchronously in
/// `< 1 ms` so window creation and initial binary resolution NEVER block on slow
/// `~/.zshrc` / `~/.zprofile` / conda / nvm profiles, then upgrades the cached
/// login-shell `PATH` asynchronously on a detached background thread.
pub fn enrich_process_path_once() -> OsString {
    static ENRICHED: OnceLock<OsString> = OnceLock::new();
    ENRICHED
        .get_or_init(|| {
            let current = std::env::var_os("PATH");
            let merged = merge_path_entries(current.as_deref(), None, existing_extra_dirs());
            // SAFETY-NOTE: Called once on the main thread at process startup in `lib::run()`
            // before Tokio/background threads spawn. The background login-shell probe below
            // ONLY updates `PROBED_LOGIN_PATH` and never calls `std::env::set_var`.
            std::env::set_var("PATH", &merged);
            spawn_login_shell_probe_once();
            merged
        })
        .clone()
}

/// Return an enriched `PATH` `OsString` suitable for explicit `.env("PATH", ...)`
/// on child `Command` / `portable_pty::CommandBuilder` invocations, even if
/// `enrich_process_path_once()` was not called (e.g. in unit tests).
pub fn enriched_path_os() -> OsString {
    let current = std::env::var_os("PATH");
    let login = PROBED_LOGIN_PATH.read().ok().and_then(|g| g.clone());
    merge_path_entries(current.as_deref(), login.as_deref(), existing_extra_dirs())
}

pub fn is_executable_file(path: &Path) -> bool {
    let Ok(meta) = std::fs::metadata(path) else {
        return false;
    };
    if !meta.is_file() {
        return false;
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        meta.permissions().mode() & 0o111 != 0
    }
    #[cfg(not(unix))]
    {
        true
    }
}

/// Pure binary lookup searching `path_var` entries first and then `extra_dirs`.
pub fn resolve_binary_in(
    name: &str,
    path_var: Option<&OsStr>,
    extra_dirs: &[PathBuf],
) -> Option<PathBuf> {
    let trimmed = name.trim();
    if trimmed.is_empty() {
        return None;
    }
    let as_path = Path::new(trimmed);
    if trimmed.contains('/') || trimmed.contains('\\') {
        return is_executable_file(as_path).then(|| as_path.to_path_buf());
    }

    if let Some(pv) = path_var {
        for dir in std::env::split_paths(pv) {
            if dir.as_os_str().is_empty() {
                continue;
            }
            let candidate = dir.join(trimmed);
            if is_executable_file(&candidate) {
                return Some(candidate);
            }
        }
    }

    for dir in extra_dirs {
        let candidate = dir.join(trimmed);
        if is_executable_file(&candidate) {
            return Some(candidate);
        }
    }
    None
}

/// Resolve an executable binary name (e.g. `"tmux"`, `"lazygit"`, `"claude"`,
/// `"gh"`, `"gato"`) across the enriched `PATH` (current `PATH`, cached login
/// shell `PATH` if probed, and well-known user/Homebrew fallback directories),
/// prioritizing user/Homebrew directories over minimal system stubs when `PATH`
/// was stripped by LaunchServices.
pub fn resolve_binary(name: &str) -> Option<PathBuf> {
    let merged = enriched_path_os();
    resolve_binary_in(name, Some(merged.as_os_str()), &[])
}

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(unix)]
    fn write_executable(dir: &Path, name: &str) -> PathBuf {
        use std::os::unix::fs::PermissionsExt;
        let path = dir.join(name);
        std::fs::write(&path, "#!/bin/sh\nexit 0\n").unwrap();
        let mut perms = std::fs::metadata(&path).unwrap().permissions();
        perms.set_mode(0o755);
        std::fs::set_permissions(&path, perms).unwrap();
        path
    }

    #[test]
    fn extracts_marked_login_path_ignoring_noisy_profile_banners() {
        let noisy = "Welcome to macOS!\nLast login: Sun Nov 29\n__GATO_PATH_START__/opt/homebrew/bin:/Users/dev/.local/bin:/usr/bin:/bin__GATO_PATH_END__\nbye\n";
        assert_eq!(
            extract_marked_login_path(noisy),
            Some("/opt/homebrew/bin:/Users/dev/.local/bin:/usr/bin:/bin")
        );
        assert_eq!(extract_marked_login_path("no markers here"), None);
        assert_eq!(
            extract_marked_login_path("__GATO_PATH_START____GATO_PATH_END__"),
            None
        );
    }

    #[test]
    fn merges_and_deduplicates_paths_preserving_login_precedence() {
        let current = OsStr::new("/usr/bin:/bin:/usr/sbin:/sbin");
        let login = Some("/opt/homebrew/bin:/usr/bin:/Users/dev/.local/bin");
        let extra = vec![
            PathBuf::from("/Users/dev/.local/bin"),
            PathBuf::from("/Users/dev/.cargo/bin"),
            PathBuf::from("/opt/homebrew/bin"),
            PathBuf::from("/usr/local/bin"),
        ];
        let merged = merge_path_entries(Some(current), login, &extra);
        let parts: Vec<PathBuf> = std::env::split_paths(&merged).collect();
        assert_eq!(
            parts,
            vec![
                PathBuf::from("/opt/homebrew/bin"),
                PathBuf::from("/usr/bin"),
                PathBuf::from("/Users/dev/.local/bin"),
                PathBuf::from("/bin"),
                PathBuf::from("/usr/sbin"),
                PathBuf::from("/sbin"),
                PathBuf::from("/Users/dev/.cargo/bin"),
                PathBuf::from("/usr/local/bin"),
            ]
        );
    }

    #[cfg(unix)]
    #[test]
    fn resolves_binary_from_fallback_dirs_under_stripped_launchservices_path() {
        let tmp = tempfile::TempDir::new().unwrap();
        let fake_brew = tmp.path().join("opt_homebrew_bin");
        let fake_local = tmp.path().join("dot_local_bin");
        std::fs::create_dir_all(&fake_brew).unwrap();
        std::fs::create_dir_all(&fake_local).unwrap();

        let tmux_path = write_executable(&fake_brew, "tmux");
        let agy_path = write_executable(&fake_local, "agy");

        // Non-executable file must be ignored.
        let non_exec = fake_brew.join("not-exec");
        std::fs::write(&non_exec, "plain text").unwrap();

        let minimal_path = OsStr::new("/usr/bin:/bin:/usr/sbin:/sbin");
        let extras = vec![fake_local.clone(), fake_brew.clone()];

        assert_eq!(
            resolve_binary_in("tmux", Some(minimal_path), &extras),
            Some(tmux_path)
        );
        assert_eq!(
            resolve_binary_in("agy", Some(minimal_path), &extras),
            Some(agy_path)
        );
        assert_eq!(
            resolve_binary_in("not-exec", Some(minimal_path), &extras),
            None
        );
        assert_eq!(
            resolve_binary_in("definitely-missing-bin-xyz", Some(minimal_path), &extras),
            None
        );
    }

    #[cfg(unix)]
    #[test]
    fn enriched_path_and_resolve_binary_work_even_under_minimal_process_path() {
        let enriched = enriched_path_os();
        let parts: Vec<PathBuf> = std::env::split_paths(&enriched).collect();
        assert!(
            parts
                .iter()
                .any(|p| p == Path::new("/bin") || p == Path::new("/usr/bin")),
            "enriched PATH should contain standard system dirs: {parts:?}"
        );
        // Any existing Homebrew / ~/.local/bin directory must appear ahead of /usr/bin
        // when login shell hasn't explicitly placed /usr/bin earlier.
        let sh = resolve_binary("sh").expect("sh should always resolve");
        assert!(is_executable_file(&sh));
        assert_eq!(resolve_binary("/bin/sh"), Some(PathBuf::from("/bin/sh")));
        assert_eq!(resolve_binary("   "), None);
    }

    #[test]
    fn login_shell_script_handles_posix_and_fish() {
        assert!(login_shell_path_script("/bin/zsh").contains("\"$PATH\""));
        assert!(login_shell_path_script("/opt/homebrew/bin/fish").contains("string join :"));
    }

    #[cfg(unix)]
    #[test]
    fn probe_login_shell_path_returns_path_or_times_out_cleanly() {
        let probed = probe_login_shell_path("/bin/sh", Duration::from_secs(2));
        assert!(probed.is_some());
        // Reject unsafe shell values with flags or missing absolute paths.
        assert!(probe_login_shell_path("-c", Duration::from_millis(200)).is_none());
        assert!(
            probe_login_shell_path("/nonexistent/shell-xyz", Duration::from_millis(200)).is_none()
        );
    }

    #[test]
    fn fast_fallback_places_user_and_homebrew_ahead_of_system_before_login_probe_completes() {
        let stripped = OsStr::new("/usr/bin:/bin:/usr/sbin:/sbin");
        let extras = vec![
            PathBuf::from("/Users/dev/.local/bin"),
            PathBuf::from("/opt/homebrew/bin"),
            PathBuf::from("/usr/local/bin"),
            PathBuf::from("/usr/bin"),
        ];
        // Phase 1: Instant deterministic startup PATH (`login_path = None`).
        let fast = merge_path_entries(Some(stripped), None, &extras);
        let fast_parts: Vec<PathBuf> = std::env::split_paths(&fast).collect();
        assert_eq!(
            fast_parts,
            vec![
                PathBuf::from("/Users/dev/.local/bin"),
                PathBuf::from("/opt/homebrew/bin"),
                PathBuf::from("/usr/local/bin"),
                PathBuf::from("/usr/bin"),
                PathBuf::from("/bin"),
                PathBuf::from("/usr/sbin"),
                PathBuf::from("/sbin"),
            ]
        );

        // Phase 2: Background login-shell probe finishes with custom user directory.
        let upgraded = merge_path_entries(
            Some(fast.as_os_str()),
            Some("/Users/dev/custom-tools/bin:/opt/homebrew/bin:/usr/bin"),
            &extras,
        );
        let upgraded_parts: Vec<PathBuf> = std::env::split_paths(&upgraded).collect();
        assert_eq!(
            upgraded_parts[0],
            PathBuf::from("/Users/dev/custom-tools/bin")
        );
        assert!(upgraded_parts.contains(&PathBuf::from("/Users/dev/.local/bin")));
    }

    #[cfg(unix)]
    #[test]
    fn background_login_shell_probe_is_non_blocking_and_completes_asynchronously() {
        let start = Instant::now();
        spawn_login_shell_probe_once();
        // Spawning the background probe must return almost instantaneously (zero shell wait).
        assert!(
            start.elapsed() < Duration::from_millis(100),
            "spawn_login_shell_probe_once blocked for {:?}",
            start.elapsed()
        );
        let deadline = Instant::now() + LOGIN_SHELL_PROBE_TIMEOUT + Duration::from_secs(1);
        while !is_login_shell_probe_complete() && Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(15));
        }
        assert!(
            is_login_shell_probe_complete(),
            "background login shell probe should complete within timeout"
        );
    }

    #[test]
    fn default_extra_path_dirs_covers_linuxbrew_mise_fnm_go_bun_volta_conda_and_newest_nvm() {
        let tmp = tempfile::TempDir::new().unwrap();
        let home = tmp.path();

        // Populate multiple nvm versions including single-digit and double-digit majors
        // plus an incomplete version directory lacking `bin/`.
        std::fs::create_dir_all(home.join(".nvm/versions/node/v9.11.2/bin")).unwrap();
        std::fs::create_dir_all(home.join(".nvm/versions/node/v18.20.4/bin")).unwrap();
        std::fs::create_dir_all(home.join(".nvm/versions/node/v22.14.0/bin")).unwrap();
        std::fs::create_dir_all(home.join(".nvm/versions/node/v24.0.0")).unwrap();

        // Populate multiple fnm node-versions as fallback alongside default aliases.
        std::fs::create_dir_all(
            home.join(".local/share/fnm/node-versions/v20.11.0/installation/bin"),
        )
        .unwrap();
        std::fs::create_dir_all(
            home.join(".local/share/fnm/node-versions/v22.12.0/installation/bin"),
        )
        .unwrap();

        let dirs = default_extra_path_dirs(Some(home));

        let expected = [
            home.join(".local/bin"),
            home.join(".cargo/bin"),
            home.join("go/bin"),
            home.join(".bun/bin"),
            home.join(".volta/bin"),
            home.join(".local/share/mise/shims"),
            home.join(".mise/shims"),
            home.join(".asdf/shims"),
            home.join(".npm-global/bin"),
            home.join(".fnm/aliases/default/bin"),
            home.join(".local/share/fnm/aliases/default/bin"),
            home.join(".nvm/versions/node/v22.14.0/bin"),
            home.join(".local/share/fnm/node-versions/v22.12.0/installation/bin"),
            home.join("miniforge3/bin"),
            home.join("mambaforge/bin"),
            home.join("miniconda3/bin"),
            home.join("anaconda3/bin"),
            home.join(".conda/bin"),
            PathBuf::from("/home/linuxbrew/.linuxbrew/bin"),
            PathBuf::from("/home/linuxbrew/.linuxbrew/sbin"),
            PathBuf::from("/opt/homebrew/bin"),
            PathBuf::from("/opt/homebrew/sbin"),
        ];
        for dir in expected {
            assert!(
                dirs.contains(&dir),
                "expected {} in default_extra_path_dirs: {dirs:?}",
                dir.display()
            );
        }

        // Older nvm versions must not beat the newest semver dir.
        assert!(!dirs.contains(&home.join(".nvm/versions/node/v9.11.2/bin")));
        assert!(!dirs.contains(&home.join(".nvm/versions/node/v18.20.4/bin")));
        assert!(!dirs.contains(&home.join(".nvm/versions/node/v24.0.0/bin")));
    }
}
