//! Embedded Lua 5.4 configuration (`~/.gato/init.lua` / `~/.config/gato/init.lua`).
//!
//! Layers Neovim-style programmatic Lua configuration on top of `config.toml`
//! (which remains the fallback and settings-UI backing store). Users can write
//! either:
//!
//! ```lua
//! local gato = require("gato")
//!
//! gato.setup({
//!   theme = {
//!     name = "kanagawa-wave",
//!     colors = { accent = "#E6C384" },
//!   },
//!   tools = {
//!     yazi = { command = "yazi", hotkey = "Alt+f" },
//!   },
//!   keys = {
//!     media_preview = "M",
//!   },
//! })
//! ```
//!
//! or WezTerm-style `return { ... }` at the end of `init.lua`.
//!
//! Errors in `init.lua` (syntax errors, runtime errors, type mismatches, or
//! runaway loops) never crash Gato: evaluation logs a warning, surfaces a
//! startup diagnostic, and falls back cleanly to `config.toml` / defaults.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::ffi::OsString;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::{
    atomic::{AtomicUsize, Ordering},
    Arc, LazyLock, Mutex,
};
use std::time::{Duration, SystemTime};

use anyhow::{anyhow, Context, Result};
use mlua::{HookTriggers, Lua, LuaOptions, LuaSerdeExt, StdLib, Table, Value, VmState};
use serde_json::{Map, Value as JsonValue};
use sha2::{Digest, Sha256};

use super::config::{Config, SessionConfig};
use super::get_app_dir;

/// Filename of the optional Lua configuration entrypoint inside `<app_dir>`.
pub const LUA_CONFIG_FILENAME: &str = "init.lua";

/// Maximum VM instructions allowed per `init.lua` evaluation before aborting
/// with a readable error (protects startup against accidental infinite loops).
const MAX_LUA_INSTRUCTIONS: usize = 2_000_000;
const HOOK_STEP_INSTRUCTIONS: u32 = 50_000;

/// Racy-clean window for [`FileStamp`]: files modified within the last 2s also
/// hash their content so rapid same-length in-place writes (e.g. fast saves or
/// unit tests on coarse-mtime filesystems) always invalidate caches, while
/// steady-state files (>2s old) perform only a single `stat(2)` syscall.
const RACY_CLEAN_WINDOW: Duration = Duration::from_secs(2);

/// Maximum cached `app_dir` entries kept in [`LUA_OVERLAY_CACHE`].
const LUA_CACHE_MAX_ENTRIES: usize = 32;

/// Maximum recursion depth and file count when fingerprinting `<app_dir>/lua/`.
const LUA_SCAN_MAX_DEPTH: usize = 4;
const LUA_SCAN_MAX_FILES: usize = 128;

#[cfg(test)]
static LUA_VM_EVAL_COUNT: AtomicUsize = AtomicUsize::new(0);

/// Metadata fingerprint of a single config file, used by the global config,
/// profile config, and `init.lua` caches to detect edits immediately while
/// avoiding file reads and parser/VM overhead on hot paths.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct FileStamp {
    pub(crate) exists: bool,
    pub(crate) len: u64,
    pub(crate) modified: Option<SystemTime>,
    #[cfg(unix)]
    pub(crate) ino: u64,
    #[cfg(unix)]
    pub(crate) ctime_secs: i64,
    #[cfg(unix)]
    pub(crate) ctime_nsec: i64,
    pub(crate) recent_content_hash: Option<[u8; 32]>,
}

impl FileStamp {
    pub(crate) fn for_path(path: &Path) -> Self {
        let Ok(meta) = fs::metadata(path) else {
            return Self {
                exists: false,
                len: 0,
                modified: None,
                #[cfg(unix)]
                ino: 0,
                #[cfg(unix)]
                ctime_secs: 0,
                #[cfg(unix)]
                ctime_nsec: 0,
                recent_content_hash: None,
            };
        };
        let modified = meta.modified().ok();
        let is_recent = match modified {
            Some(mtime) => match SystemTime::now().duration_since(mtime) {
                Ok(age) => age <= RACY_CLEAN_WINDOW,
                Err(_) => true, // future mtime: treat as racy
            },
            None => true,
        };
        let recent_content_hash = if is_recent {
            fs::read(path)
                .ok()
                .map(|bytes| Sha256::digest(&bytes).into())
        } else {
            None
        };
        #[cfg(unix)]
        {
            use std::os::unix::fs::MetadataExt;
            Self {
                exists: true,
                len: meta.len(),
                modified,
                ino: meta.ino(),
                ctime_secs: meta.ctime(),
                ctime_nsec: meta.ctime_nsec(),
                recent_content_hash,
            }
        }
        #[cfg(not(unix))]
        {
            Self {
                exists: true,
                len: meta.len(),
                modified,
                recent_content_hash,
            }
        }
    }
}

/// Fingerprint `<app_dir>/init.lua` and any `*.lua` helper modules under
/// `<app_dir>` and `<app_dir>/lua/` so live reload invalidates immediately when
/// either `init.lua` or a `require(...)`d Lua module is edited.
pub(crate) fn lua_fingerprint(app_dir: &Path) -> Vec<(PathBuf, FileStamp)> {
    let init_path = lua_config_path_in(app_dir);
    let init_stamp = FileStamp::for_path(&init_path);
    if !init_stamp.exists {
        return vec![(init_path, init_stamp)];
    }

    let mut files = vec![(init_path.clone(), init_stamp)];
    // Top-level `<app_dir>/*.lua` modules (besides `init.lua`)
    if let Ok(entries) = fs::read_dir(app_dir) {
        for entry in entries.flatten() {
            if files.len() >= LUA_SCAN_MAX_FILES {
                break;
            }
            let path = entry.path();
            if path != init_path
                && path.extension().and_then(|e| e.to_str()) == Some("lua")
                && path.is_file()
            {
                let stamp = FileStamp::for_path(&path);
                files.push((path, stamp));
            }
        }
    }
    // Neovim-style `<app_dir>/lua/**/*.lua` modules
    let lua_subdir = app_dir.join("lua");
    if lua_subdir.is_dir() {
        collect_lua_files(&lua_subdir, 0, &mut files);
    }
    files.sort_by(|a, b| a.0.cmp(&b.0));
    files
}

fn collect_lua_files(dir: &Path, depth: usize, out: &mut Vec<(PathBuf, FileStamp)>) {
    if depth >= LUA_SCAN_MAX_DEPTH || out.len() >= LUA_SCAN_MAX_FILES {
        return;
    }
    let Ok(entries) = fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        if out.len() >= LUA_SCAN_MAX_FILES {
            break;
        }
        let path = entry.path();
        if let Ok(ft) = entry.file_type() {
            if ft.is_dir() {
                collect_lua_files(&path, depth + 1, out);
            } else if path.extension().and_then(|e| e.to_str()) == Some("lua") {
                let stamp = FileStamp::for_path(&path);
                out.push((path, stamp));
            }
        }
    }
}

pub(crate) type EnvSnapshot = Vec<(String, Option<OsString>)>;

pub(crate) fn env_snapshot_matches(observed: &[(String, Option<OsString>)]) -> bool {
    observed.iter().all(|(k, v)| std::env::var_os(k) == *v)
}

struct CachedLuaOverlay {
    files: Vec<(PathBuf, FileStamp)>,
    observed_env: EnvSnapshot,
    result: std::result::Result<JsonValue, String>,
}

static LUA_OVERLAY_CACHE: LazyLock<Mutex<HashMap<PathBuf, CachedLuaOverlay>>> =
    LazyLock::new(|| Mutex::new(HashMap::new()));

#[cfg(test)]
pub(crate) fn invalidate_lua_cache() {
    if let Ok(mut cache) = LUA_OVERLAY_CACHE.lock() {
        cache.clear();
    }
}

/// Return the path to `<app_dir>/init.lua`.
pub fn lua_config_path() -> Result<PathBuf> {
    Ok(get_app_dir()?.join(LUA_CONFIG_FILENAME))
}

/// Return the path to `init.lua` inside a specific app directory.
pub fn lua_config_path_in(app_dir: &Path) -> PathBuf {
    app_dir.join(LUA_CONFIG_FILENAME)
}

/// Whether `<app_dir>/init.lua` currently exists.
pub fn lua_config_exists() -> bool {
    lua_config_path().map(|p| p.exists()).unwrap_or(false)
}

/// Apply `<app_dir>/init.lua` (if present) on top of `base`, returning the
/// effective [`Config`] and an optional human-readable warning if `init.lua`
/// failed to parse, run, or deserialize.
///
/// Reuses the cached Lua overlay when `init.lua`, its `lua/` modules, and any
/// environment variables queried via `gato.env`/`gato.is_ssh` are unchanged so
/// hot paths never recreate a Lua 5.4 VM, while preserving instant live reload.
///
/// On any Lua error, `base` is returned untouched so Gato never crashes on a
/// typo in `init.lua` and preserves every `config.toml` setting.
pub fn apply_init_lua(base: Config, app_dir: &Path) -> (Config, Option<String>) {
    let (cfg, warn, _env) = apply_init_lua_with_env(base, app_dir);
    (cfg, warn)
}

/// Same as [`apply_init_lua`], also returning the environment variables read
/// by `init.lua` so the global `Config::load` cache can track them too.
pub(crate) fn apply_init_lua_with_env(
    base: Config,
    app_dir: &Path,
) -> (Config, Option<String>, EnvSnapshot) {
    let path = lua_config_path_in(app_dir);
    let files = lua_fingerprint(app_dir);
    if !files.iter().any(|(p, stamp)| p == &path && stamp.exists) {
        return (base, None, Vec::new());
    }

    // Fast path: reuse cached overlay when file stamps and observed env match.
    let cached = {
        let cache = LUA_OVERLAY_CACHE.lock().unwrap_or_else(|p| p.into_inner());
        cache
            .get(app_dir)
            .filter(|entry| entry.files == files && env_snapshot_matches(&entry.observed_env))
            .map(|entry| (entry.result.clone(), entry.observed_env.clone()))
    };

    if let Some((result, observed_env)) = cached {
        return match result {
            Ok(overlay) => match merge_overlay_onto_config(&base, &overlay) {
                Ok(merged) => (merged, None, observed_env),
                Err(err) => (base, Some(format_lua_warning(&path, &err)), observed_env),
            },
            Err(msg) => (base, Some(msg), observed_env),
        };
    }

    // Cache miss: evaluate init.lua in a fresh sandboxed Lua 5.4 VM.
    let (eval_result, observed_env) = match fs::read_to_string(&path)
        .with_context(|| format!("could not read {}", path.display()))
    {
        Ok(source) => match eval_lua_source_tracked(&source, app_dir, &path) {
            Ok((overlay, env)) => (Ok(overlay), env),
            Err((err, env)) => (Err(format_lua_warning(&path, &err)), env),
        },
        Err(err) => (Err(format_lua_warning(&path, &err)), Vec::new()),
    };

    if let Err(ref msg) = eval_result {
        tracing::warn!(target: "session.lua_config", "{msg}");
    }

    {
        let mut cache = LUA_OVERLAY_CACHE.lock().unwrap_or_else(|p| p.into_inner());
        if cache.len() >= LUA_CACHE_MAX_ENTRIES && !cache.contains_key(app_dir) {
            cache.clear();
        }
        cache.insert(
            app_dir.to_path_buf(),
            CachedLuaOverlay {
                files,
                observed_env: observed_env.clone(),
                result: eval_result.clone(),
            },
        );
    }

    match eval_result {
        Ok(overlay) => match merge_overlay_onto_config(&base, &overlay) {
            Ok(merged) => (merged, None, observed_env),
            Err(err) => {
                let msg = format_lua_warning(&path, &err);
                tracing::warn!(target: "session.lua_config", "{msg}");
                (base, Some(msg), observed_env)
            }
        },
        Err(msg) => (base, Some(msg), observed_env),
    }
}

/// Probe `<app_dir>/init.lua` for syntax, runtime, or schema errors so startup
/// surfaces (the TUI startup modal, CLI stderr, `gato settings explain`) can
/// show a clear diagnostic when `init.lua` fell back to `config.toml`.
///
/// Returns `None` when `init.lua` does not exist or evaluates cleanly.
pub fn probe_lua_config() -> Option<String> {
    let app_dir = get_app_dir().ok()?;
    let path = lua_config_path_in(&app_dir);
    if !path.exists() {
        return None;
    }
    let base = Config::load_toml_only().unwrap_or_default();
    match eval_and_merge(&base, &app_dir, &path) {
        Ok(_) => None,
        Err(err) => Some(format_lua_warning(&path, &err)),
    }
}

fn format_lua_warning(path: &Path, err: &anyhow::Error) -> String {
    format!(
        "Failed to load Lua config ({}); falling back to config.toml.\n{err:#}",
        path.display()
    )
}

fn eval_and_merge(base: &Config, app_dir: &Path, init_path: &Path) -> Result<Config> {
    let source = fs::read_to_string(init_path)
        .with_context(|| format!("could not read {}", init_path.display()))?;
    let overlay = eval_lua_source(&source, app_dir, init_path)?;
    merge_overlay_onto_config(base, &overlay)
}

/// Execute `source` in a sandboxed Lua 5.4 VM configured with `require("gato")`
/// and `<app_dir>/lua/?.lua` module search paths, returning the normalized
/// JSON overlay object.
pub fn eval_lua_source(source: &str, app_dir: &Path, chunk_path: &Path) -> Result<JsonValue> {
    eval_lua_source_tracked(source, app_dir, chunk_path)
        .map(|(overlay, _)| overlay)
        .map_err(|(err, _)| err)
}

type ObservedEnvMap = Arc<Mutex<BTreeMap<String, Option<OsString>>>>;
type TrackedEvalResult =
    std::result::Result<(JsonValue, EnvSnapshot), (anyhow::Error, EnvSnapshot)>;

fn eval_lua_source_tracked(source: &str, app_dir: &Path, chunk_path: &Path) -> TrackedEvalResult {
    #[cfg(test)]
    LUA_VM_EVAL_COUNT.fetch_add(1, Ordering::Relaxed);

    let observed_env: ObservedEnvMap = Arc::new(Mutex::new(BTreeMap::new()));
    let snapshot_env = |map: &ObservedEnvMap| -> EnvSnapshot {
        map.lock()
            .unwrap_or_else(|p| p.into_inner())
            .iter()
            .map(|(k, v)| (k.clone(), v.clone()))
            .collect()
    };

    let res = (|| -> Result<JsonValue> {
        let lua = Lua::new_with(StdLib::ALL_SAFE, LuaOptions::default())
            .map_err(|e| anyhow!("failed to initialize Lua 5.4 VM: {e}"))?;

        // Guard against runaway loops during config evaluation.
        let executed = Arc::new(AtomicUsize::new(0));
        let executed_hook = Arc::clone(&executed);
        lua.set_hook(
            HookTriggers::new().every_nth_instruction(HOOK_STEP_INSTRUCTIONS),
            move |_lua, _debug| {
                let total = executed_hook
                    .fetch_add(HOOK_STEP_INSTRUCTIONS as usize, Ordering::Relaxed)
                    + HOOK_STEP_INSTRUCTIONS as usize;
                if total > MAX_LUA_INSTRUCTIONS {
                    Err(mlua::Error::RuntimeError(format!(
                        "init.lua exceeded instruction limit ({MAX_LUA_INSTRUCTIONS} instructions)"
                    )))
                } else {
                    Ok(VmState::Continue)
                }
            },
        );

        // Configure Neovim-style `package.path` (<app_dir>/lua/?.lua, etc.) and
        // disable native C module loading for safety.
        configure_package_paths(&lua, app_dir)
            .map_err(|e| anyhow!("failed to configure Lua package.path: {e}"))?;

        // Register built-in `gato` module (`require("gato")`) and capture calls to
        // `gato.setup(opts)`.
        let setup_calls: Arc<Mutex<Vec<JsonValue>>> = Arc::new(Mutex::new(Vec::new()));
        let gato_module = build_gato_module(
            &lua,
            app_dir,
            Arc::clone(&setup_calls),
            Arc::clone(&observed_env),
        )
        .map_err(|e| anyhow!("failed to build built-in 'gato' Lua module: {e}"))?;

        let package: Table = lua
            .globals()
            .get("package")
            .map_err(|e| anyhow!("Lua 'package' table unavailable: {e}"))?;
        let loaded: Table = package
            .get("loaded")
            .map_err(|e| anyhow!("Lua 'package.loaded' table unavailable: {e}"))?;
        loaded
            .set("gato", gato_module.clone())
            .map_err(|e| anyhow!("failed to register 'gato' in package.loaded: {e}"))?;
        lua.globals()
            .set("gato", gato_module)
            .map_err(|e| anyhow!("failed to register global 'gato': {e}"))?;

        // Execute the user's init.lua chunk.
        let chunk_name = format!("@{}", chunk_path.display());
        let returned: Value = lua
            .load(source)
            .set_name(&chunk_name)
            .eval()
            .map_err(|e| anyhow!("{e}"))?;

        // Combine `gato.setup(...)` calls (in order) and an optional returned table
        // (`return { ... }`).
        let mut combined = JsonValue::Object(Map::new());
        let calls = setup_calls
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        for call in calls.iter() {
            merge_overlay_objects(&mut combined, call);
        }

        match returned {
            Value::Nil => {}
            Value::Table(_) => {
                let ret_json = lua_table_to_json(&lua, returned)
                    .map_err(|e| anyhow!("invalid returned config table: {e}"))?;
                // If the user wrote `return gato.setup({...})`, the returned table
                // equals the last setup call; merging is idempotent either way.
                if calls.last() != Some(&ret_json) {
                    merge_overlay_objects(&mut combined, &ret_json);
                }
            }
            other => {
                return Err(anyhow!(
                    "init.lua must return nil or a config table, got {}",
                    other.type_name()
                ));
            }
        }

        Ok(normalize_lua_shorthands(combined))
    })();

    let env = snapshot_env(&observed_env);
    match res {
        Ok(overlay) => Ok((overlay, env)),
        Err(err) => Err((err, env)),
    }
}

fn configure_package_paths(lua: &Lua, app_dir: &Path) -> mlua::Result<()> {
    let package: Table = lua.globals().get("package")?;
    let existing: String = package.get("path").unwrap_or_default();
    let dir = app_dir.to_string_lossy();
    let custom = format!("{dir}/lua/?.lua;{dir}/lua/?/init.lua;{dir}/?.lua;{dir}/?/init.lua");
    let full_path = if existing.is_empty() {
        custom
    } else {
        format!("{custom};{existing}")
    };
    package.set("path", full_path)?;
    // Disallow loading arbitrary native shared libraries from init.lua.
    package.set("cpath", "")?;
    Ok(())
}

fn build_gato_module(
    lua: &Lua,
    app_dir: &Path,
    setup_calls: Arc<Mutex<Vec<JsonValue>>>,
    observed_env: ObservedEnvMap,
) -> mlua::Result<Table> {
    let gato = lua.create_table()?;

    let calls = Arc::clone(&setup_calls);
    gato.set(
        "setup",
        lua.create_function(move |lua, opts: Value| {
            let json = match &opts {
                Value::Nil => JsonValue::Object(Map::new()),
                Value::Table(_) => lua_table_to_json(lua, opts.clone())?,
                other => {
                    return Err(mlua::Error::RuntimeError(format!(
                        "gato.setup(opts) expects a table, got {}",
                        other.type_name()
                    )));
                }
            };
            calls
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner())
                .push(json);
            Ok(opts)
        })?,
    )?;

    gato.set(
        "os",
        lua.create_function(|_, ()| Ok(std::env::consts::OS.to_string()))?,
    )?;

    gato.set(
        "arch",
        lua.create_function(|_, ()| Ok(std::env::consts::ARCH.to_string()))?,
    )?;

    let env_for_host = Arc::clone(&observed_env);
    gato.set(
        "hostname",
        lua.create_function(move |_, ()| {
            record_env_lookup(&env_for_host, "HOSTNAME");
            record_env_lookup(&env_for_host, "COMPUTERNAME");
            Ok(current_hostname())
        })?,
    )?;

    let env_for_ssh = Arc::clone(&observed_env);
    gato.set(
        "is_ssh",
        lua.create_function(move |_, ()| {
            record_env_lookup(&env_for_ssh, "SSH_TTY");
            record_env_lookup(&env_for_ssh, "SSH_CONNECTION");
            Ok(is_ssh_session())
        })?,
    )?;

    let env_for_get = Arc::clone(&observed_env);
    gato.set(
        "env",
        lua.create_function(move |_, (name, default): (String, Option<String>)| {
            record_env_lookup(&env_for_get, &name);
            Ok(std::env::var(&name).ok().or(default))
        })?,
    )?;

    let config_dir = app_dir.to_string_lossy().to_string();
    gato.set(
        "config_dir",
        lua.create_function(move |_, ()| Ok(config_dir.clone()))?,
    )?;

    Ok(gato)
}

fn record_env_lookup(observed: &ObservedEnvMap, name: &str) {
    let val = std::env::var_os(name);
    observed
        .lock()
        .unwrap_or_else(|p| p.into_inner())
        .entry(name.to_string())
        .or_insert(val);
}

fn current_hostname() -> String {
    #[cfg(unix)]
    {
        let mut buf = [0u8; 256];
        // SAFETY: `buf` is valid for writes of `buf.len()` bytes.
        let rc = unsafe { libc::gethostname(buf.as_mut_ptr().cast::<libc::c_char>(), buf.len()) };
        if rc == 0 {
            let end = buf.iter().position(|&b| b == 0).unwrap_or(buf.len());
            if let Ok(s) = std::str::from_utf8(&buf[..end]) {
                let trimmed = s.trim();
                if !trimmed.is_empty() {
                    return trimmed.to_string();
                }
            }
        }
    }
    std::env::var("HOSTNAME")
        .or_else(|_| std::env::var("COMPUTERNAME"))
        .unwrap_or_default()
}

fn is_ssh_session() -> bool {
    ["SSH_TTY", "SSH_CONNECTION"]
        .iter()
        .any(|var| std::env::var_os(var).is_some_and(|v| !v.is_empty()))
}

/// Convert a Lua table into a `serde_json::Value` using `mlua`'s serde support
/// (`LuaSerdeExt`), normalizing an empty top-level Lua table `{}` to a JSON
/// object `{}` rather than an empty JSON array `[]`.
fn lua_table_to_json(lua: &Lua, value: Value) -> mlua::Result<JsonValue> {
    let json: JsonValue = lua.from_value(value)?;
    match json {
        JsonValue::Array(arr) if arr.is_empty() => Ok(JsonValue::Object(Map::new())),
        other => Ok(other),
    }
}

/// Normalize Neovim-friendly ergonomic shorthands into Gato's canonical
/// [`Config`] JSON shape:
///
/// - `theme = "kanagawa-wave"` -> `theme = { name = "kanagawa-wave" }`
/// - `keys = { media_preview = "M", ... }` -> merged into `keybindings`
/// - `ui = { ... }` -> routes theme knobs (`theme`, `color_mode`,
///   `idle_decay_minutes`, `colors`) to `theme` and `SessionConfig` UI fields
///   (`strict_hotkeys`, `mouse_capture`, `host_tab_title`,
///   `show_diagnostics_pane`, `unread_indicator`, `favorites_first`, etc.) to
///   `session`.
fn normalize_lua_shorthands(mut root: JsonValue) -> JsonValue {
    let Some(map) = root.as_object_mut() else {
        return root;
    };

    // 1. `theme = "kanagawa-wave"` string shorthand -> `theme = { name = "kanagawa-wave" }`
    if let Some(JsonValue::String(name)) = map.get("theme").cloned() {
        let mut theme_obj = Map::new();
        theme_obj.insert("name".to_string(), JsonValue::String(name));
        map.insert("theme".to_string(), JsonValue::Object(theme_obj));
    }

    // 2. `keys = { ... }` shorthand -> `keybindings = { ... }`
    if let Some(JsonValue::Object(keys_obj)) = map.remove("keys") {
        let entry = map
            .entry("keybindings".to_string())
            .or_insert_with(|| JsonValue::Object(Map::new()));
        if let JsonValue::Object(kb_map) = entry {
            for (k, v) in keys_obj {
                kb_map.entry(k).or_insert(v);
            }
        } else {
            *entry = JsonValue::Object(keys_obj);
        }
    }

    // 3. `ui = { ... }` ergonomic shorthand -> routes into `theme` / `session`
    if let Some(JsonValue::Object(ui_obj)) = map.remove("ui") {
        let session_keys = known_session_keys();
        let mut theme_patch = Map::new();
        let mut session_patch = Map::new();

        for (k, v) in ui_obj {
            match k.as_str() {
                "theme" => match v {
                    JsonValue::String(name) => {
                        theme_patch.insert("name".to_string(), JsonValue::String(name));
                    }
                    JsonValue::Object(obj) => {
                        for (tk, tv) in obj {
                            theme_patch.insert(tk, tv);
                        }
                    }
                    _ => {}
                },
                "color_mode" | "idle_decay_minutes" | "colors" => {
                    theme_patch.insert(k, v);
                }
                other if session_keys.contains(other) => {
                    session_patch.insert(k, v);
                }
                _ => {
                    // Preserve unrecognized `ui.*` keys under `session` so
                    // type errors or future fields aren't silently eaten.
                    session_patch.insert(k, v);
                }
            }
        }

        if !theme_patch.is_empty() {
            let target = map
                .entry("theme".to_string())
                .or_insert_with(|| JsonValue::Object(Map::new()));
            // Explicit top-level `theme.*` takes precedence over `ui.*`
            let mut merged = JsonValue::Object(theme_patch);
            merge_overlay_objects(&mut merged, target);
            *target = merged;
        }
        if !session_patch.is_empty() {
            let target = map
                .entry("session".to_string())
                .or_insert_with(|| JsonValue::Object(Map::new()));
            // Explicit top-level `session.*` takes precedence over `ui.*`
            let mut merged = JsonValue::Object(session_patch);
            merge_overlay_objects(&mut merged, target);
            *target = merged;
        }
    }

    root
}

fn known_session_keys() -> &'static HashSet<String> {
    static KEYS: LazyLock<HashSet<String>> = LazyLock::new(|| {
        serde_json::to_value(SessionConfig::default())
            .ok()
            .and_then(|v| v.as_object().cloned())
            .map(|m| m.keys().cloned().collect())
            .unwrap_or_default()
    });
    &KEYS
}

/// Deep-merge a Lua overlay object onto `base` and deserialize back into
/// [`Config`].
pub fn merge_overlay_onto_config(base: &Config, overlay: &JsonValue) -> Result<Config> {
    let mut base_json =
        serde_json::to_value(base).context("failed to serialize base config before Lua overlay")?;
    merge_lua_json(&mut base_json, overlay, None);
    serde_json::from_value::<Config>(base_json)
        .map_err(|e| anyhow!("invalid value in init.lua config: {e}"))
}

/// Deep-merge two overlay objects before applying them to `Config`.
fn merge_overlay_objects(base: &mut JsonValue, overlay: &JsonValue) {
    let (JsonValue::Object(base_map), JsonValue::Object(over_map)) = (&mut *base, overlay) else {
        *base = overlay.clone();
        return;
    };
    for (k, v) in over_map {
        match base_map.get_mut(k) {
            Some(existing) if existing.is_object() && v.is_object() => {
                merge_overlay_objects(existing, v);
            }
            _ => {
                base_map.insert(k.clone(), v.clone());
            }
        }
    }
}

/// Keys whose Rust type is a map (`HashMap` / `BTreeMap` / `toml::Table`) that
/// may be absent from `base_json` due to `skip_serializing_if`. In Lua an empty
/// `{}` deserializes as `[]`; knowing these keys lets `tools = {}` or
/// `colors = {}` coerce cleanly to `{}` instead of failing serde deserialization.
fn is_known_map_key(key: &str) -> bool {
    matches!(
        key,
        "tools"
            | "agents"
            | "plugins"
            | "keybindings"
            | "colors"
            | "custom_agents"
            | "agent_extra_args"
            | "agent_command_override"
            | "agent_detect_as"
            | "agent_acp_cmd"
            | "smart_rename_model"
            | "acp_defaults"
            | "status_map"
            | "targets"
            | "settings"
            | "effort_by_model"
    )
}

/// Deep-merge `overlay` into serialized `Config` JSON, resolving Lua's empty
/// table `{}` ambiguity (`[]` vs `{}`) against the target schema.
fn merge_lua_json(base: &mut JsonValue, overlay: &JsonValue, current_key: Option<&str>) {
    // Handle empty Lua table `{}` that mlua's serde encoded as `[]`.
    if let JsonValue::Array(arr) = overlay {
        if arr.is_empty() {
            if base.is_object() || current_key.is_some_and(is_known_map_key) {
                return;
            }
            *base = JsonValue::Array(Vec::new());
            return;
        }
    }

    let (JsonValue::Object(base_map), JsonValue::Object(over_map)) = (&mut *base, overlay) else {
        *base = overlay.clone();
        return;
    };

    for (key, over_val) in over_map {
        match base_map.get_mut(key) {
            Some(base_val) if base_val.is_object() && over_val.is_object() => {
                merge_lua_json(base_val, over_val, Some(key));
            }
            Some(base_val)
                if base_val.is_object() && over_val.as_array().is_some_and(Vec::is_empty) =>
            {
                // Empty `{}` merged onto an existing object is a no-op.
            }
            Some(base_val)
                if base_val.is_array() && over_val.as_object().is_some_and(Map::is_empty) =>
            {
                *base_val = JsonValue::Array(Vec::new());
            }
            None if over_val.as_array().is_some_and(Vec::is_empty) && is_known_map_key(key) => {
                // Absent skip_serializing_if map + empty `{}` stays empty default.
            }
            _ => {
                base_map.insert(key.clone(), over_val.clone());
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::session::config::{ColorMode, UpdateCheckMode};
    use crate::session::test_support::EnvGuard;
    use crate::tui::styles::load_theme_with_overrides;
    use ratatui::style::Color;
    use serial_test::serial;

    #[test]
    fn gato_setup_applies_nested_config_and_shorthands() {
        let dir = tempfile::tempdir().unwrap();
        fs::write(
            dir.path().join("init.lua"),
            r##"
local gato = require("gato")

gato.setup({
    theme = "kanagawa-wave",
    updates = {
        update_check_mode = "off",
    },
    session = {
        strict_hotkeys = true,
        confirm_delete = false,
    },
    ui = {
        show_diagnostics_pane = true,
    },
    keys = {
        media_preview = "Ctrl+M",
        diff = "Ctrl+G",
    },
    tools = {
        yazi = { command = "yazi", hotkey = "Alt+f" },
    },
})
"##,
        )
        .unwrap();

        let (cfg, warn) = apply_init_lua(Config::default(), dir.path());
        assert!(warn.is_none(), "unexpected Lua warning: {warn:?}");
        assert_eq!(cfg.theme.name, "kanagawa-wave");
        assert_eq!(cfg.updates.update_check_mode, UpdateCheckMode::Off);
        assert!(cfg.session.strict_hotkeys);
        assert!(!cfg.session.confirm_delete);
        assert!(cfg.session.show_diagnostics_pane);
        assert_eq!(
            cfg.keybindings.get("media_preview").map(String::as_str),
            Some("Ctrl+M")
        );
        assert_eq!(
            cfg.keybindings.get("diff").map(String::as_str),
            Some("Ctrl+G")
        );
        let yazi = cfg.tools.get("yazi").expect("yazi tool configured");
        assert_eq!(yazi.command, "yazi");
        assert_eq!(yazi.hotkey.as_deref(), Some("Alt+f"));
    }

    #[test]
    fn return_table_wezterm_style_works() {
        let dir = tempfile::tempdir().unwrap();
        fs::write(
            dir.path().join("init.lua"),
            r##"
return {
    default_profile = "work",
    theme = {
        name = "tokyo-night-storm",
        color_mode = "palette",
    },
    sound = {
        enabled = true,
    },
}
"##,
        )
        .unwrap();

        let (cfg, warn) = apply_init_lua(Config::default(), dir.path());
        assert!(warn.is_none(), "unexpected Lua warning: {warn:?}");
        assert_eq!(cfg.default_profile, "work");
        assert_eq!(cfg.theme.name, "tokyo-night-storm");
        assert_eq!(cfg.theme.color_mode, ColorMode::Palette);
        assert!(cfg.sound.enabled);
    }

    #[test]
    fn return_gato_setup_does_not_conflict() {
        let dir = tempfile::tempdir().unwrap();
        fs::write(
            dir.path().join("init.lua"),
            r##"
local gato = require("gato")
return gato.setup({
    theme = "dracula",
    tools = {
        lazygit = { command = "lazygit", hotkey = "Alt+g" },
    },
})
"##,
        )
        .unwrap();

        let (cfg, warn) = apply_init_lua(Config::default(), dir.path());
        assert!(warn.is_none(), "unexpected Lua warning: {warn:?}");
        assert_eq!(cfg.theme.name, "dracula");
        assert_eq!(cfg.tools["lazygit"].command, "lazygit");
    }

    #[test]
    #[serial]
    fn dynamic_branching_with_ssh_os_hostname_and_env() {
        let dir = tempfile::tempdir().unwrap();
        fs::write(
            dir.path().join("init.lua"),
            r##"
local gato = require("gato")

local mode = gato.is_ssh() and "palette" or "truecolor"
local os_name = gato.os()
local custom_profile = gato.env("GATO_TEST_PROFILE", "fallback")
local host = gato.hostname()

gato.setup({
    default_profile = custom_profile .. "-" .. os_name,
    theme = {
        name = gato.is_ssh() and "kanagawa-wave" or "empire",
        color_mode = mode,
    },
    session = {
        -- Confirm hostname() returned a string
        host_tab_title = type(host) == "string",
    },
})
"##,
        )
        .unwrap();

        {
            let _g = EnvGuard::set(&[("SSH_TTY", "/dev/pts/1"), ("GATO_TEST_PROFILE", "remote")]);
            let (cfg, warn) = apply_init_lua(Config::default(), dir.path());
            assert!(warn.is_none(), "unexpected Lua warning: {warn:?}");
            assert_eq!(cfg.theme.name, "kanagawa-wave");
            assert_eq!(cfg.theme.color_mode, ColorMode::Palette);
            assert_eq!(
                cfg.default_profile,
                format!("remote-{}", std::env::consts::OS)
            );
            assert!(cfg.session.host_tab_title);
        }

        {
            let _g = EnvGuard::unset(&["SSH_TTY", "SSH_CONNECTION", "GATO_TEST_PROFILE"]);
            let (cfg, warn) = apply_init_lua(Config::default(), dir.path());
            assert!(warn.is_none(), "unexpected Lua warning: {warn:?}");
            assert_eq!(cfg.theme.name, "empire");
            assert_eq!(cfg.theme.color_mode, ColorMode::Truecolor);
            assert_eq!(
                cfg.default_profile,
                format!("fallback-{}", std::env::consts::OS)
            );
        }
    }

    #[test]
    fn modular_require_from_lua_subdir() {
        let dir = tempfile::tempdir().unwrap();
        let lua_dir = dir.path().join("lua");
        let nested_dir = lua_dir.join("keymaps");
        fs::create_dir_all(&nested_dir).unwrap();

        fs::write(
            lua_dir.join("tools.lua"),
            r##"
return {
    yazi = { command = "yazi", hotkey = "Alt+f" },
    btop = { command = "btop", hotkey = "Alt+b" },
}
"##,
        )
        .unwrap();

        fs::write(
            nested_dir.join("init.lua"),
            r##"
return {
    media_preview = "Ctrl+V",
}
"##,
        )
        .unwrap();

        fs::write(
            dir.path().join("init.lua"),
            r##"
local gato = require("gato")
local tools = require("tools")
local keys = require("keymaps")

gato.setup({
    theme = "kanagawa-wave",
    tools = tools,
    keys = keys,
})
"##,
        )
        .unwrap();

        let (cfg, warn) = apply_init_lua(Config::default(), dir.path());
        assert!(warn.is_none(), "unexpected Lua warning: {warn:?}");
        assert_eq!(cfg.tools["yazi"].command, "yazi");
        assert_eq!(cfg.tools["yazi"].hotkey.as_deref(), Some("Alt+f"));
        assert_eq!(cfg.tools["btop"].command, "btop");
        assert_eq!(
            cfg.keybindings.get("media_preview").map(String::as_str),
            Some("Ctrl+V")
        );
    }

    #[test]
    fn custom_theme_color_overrides_apply_to_loaded_theme() {
        let dir = tempfile::tempdir().unwrap();
        fs::write(
            dir.path().join("init.lua"),
            r##"
local gato = require("gato")

gato.setup({
    theme = {
        name = "kanagawa-wave",
        colors = {
            accent = "#E6C384",
            background = "#16161D",
            running = "#98BB6C",
        },
    },
})
"##,
        )
        .unwrap();

        let (cfg, warn) = apply_init_lua(Config::default(), dir.path());
        assert!(warn.is_none(), "unexpected Lua warning: {warn:?}");
        assert_eq!(cfg.theme.name, "kanagawa-wave");
        assert_eq!(
            cfg.theme.colors.get("accent").map(String::as_str),
            Some("#E6C384")
        );

        let theme = load_theme_with_overrides(&cfg.effective_theme_name(), &cfg.theme.colors);
        assert_eq!(theme.accent, Color::Rgb(0xE6, 0xC3, 0x84));
        assert_eq!(theme.background, Color::Rgb(0x16, 0x16, 0x1D));
        assert_eq!(theme.running, Color::Rgb(0x98, 0xBB, 0x6C));
        // Unoverridden tokens preserve kanagawa-wave defaults.
        assert_eq!(theme.title, Color::Rgb(0x7e, 0x9c, 0xd8));
    }

    #[test]
    fn deep_merge_preserves_toml_base_settings() {
        let dir = tempfile::tempdir().unwrap();
        let toml_base: Config = toml::from_str(
            r##"
default_profile = "personal"

[theme]
name = "empire"
idle_decay_minutes = 15

[session]
yolo_mode_default = true
confirm_delete = false

[tools.lazygit]
command = "lazygit"
hotkey = "Alt+g"
"##,
        )
        .unwrap();

        fs::write(
            dir.path().join("init.lua"),
            r##"
local gato = require("gato")

gato.setup({
    theme = {
        name = "kanagawa-wave",
    },
    session = {
        strict_hotkeys = true,
    },
    tools = {
        yazi = { command = "yazi", hotkey = "Alt+f" },
    },
})
"##,
        )
        .unwrap();

        let (cfg, warn) = apply_init_lua(toml_base, dir.path());
        assert!(warn.is_none(), "unexpected Lua warning: {warn:?}");
        // Overridden by Lua:
        assert_eq!(cfg.theme.name, "kanagawa-wave");
        assert!(cfg.session.strict_hotkeys);
        assert_eq!(cfg.tools["yazi"].command, "yazi");
        // Preserved from config.toml:
        assert_eq!(cfg.default_profile, "personal");
        assert_eq!(cfg.theme.idle_decay_minutes, 15);
        assert!(cfg.session.yolo_mode_default);
        assert!(!cfg.session.confirm_delete);
        assert_eq!(cfg.tools["lazygit"].command, "lazygit");
        assert_eq!(cfg.tools["lazygit"].hotkey.as_deref(), Some("Alt+g"));
    }

    #[test]
    fn syntax_error_falls_back_gracefully_to_base_config() {
        let dir = tempfile::tempdir().unwrap();
        fs::write(
            dir.path().join("init.lua"),
            "local gato = require('gato')\ngato.setup({ theme = ",
        )
        .unwrap();

        let mut base = Config::default();
        base.theme.name = "empire".to_string();
        base.default_profile = "work".to_string();

        let (cfg, warn) = apply_init_lua(base, dir.path());
        let warning = warn.expect("syntax error must return a readable warning");
        assert!(
            warning.contains("init.lua"),
            "warning should mention init.lua: {warning}"
        );
        assert!(
            warning.contains("falling back to config.toml"),
            "warning should mention fallback: {warning}"
        );
        assert_eq!(cfg.theme.name, "empire");
        assert_eq!(cfg.default_profile, "work");
    }

    #[test]
    fn runtime_error_and_infinite_loop_fall_back_gracefully() {
        let dir = tempfile::tempdir().unwrap();
        fs::write(dir.path().join("init.lua"), "error('boom in init.lua')").unwrap();

        let mut base = Config::default();
        base.theme.name = "dracula".to_string();

        let (cfg, warn) = apply_init_lua(base.clone(), dir.path());
        let warning = warn.expect("runtime error must produce warning");
        assert!(warning.contains("boom in init.lua"), "{warning}");
        assert_eq!(cfg.theme.name, "dracula");

        // Runaway infinite loop must terminate cleanly via the instruction hook.
        fs::write(dir.path().join("init.lua"), "while true do end").unwrap();
        let (cfg, warn) = apply_init_lua(base, dir.path());
        let warning = warn.expect("infinite loop must trigger instruction limit warning");
        assert!(warning.contains("instruction limit"), "{warning}");
        assert_eq!(cfg.theme.name, "dracula");
    }

    #[test]
    fn empty_tables_in_lua_do_not_break_deserialization() {
        let dir = tempfile::tempdir().unwrap();
        fs::write(
            dir.path().join("init.lua"),
            r##"
local gato = require("gato")
gato.setup({
    theme = { name = "kanagawa-wave", colors = {} },
    tools = {},
    keys = {},
})
"##,
        )
        .unwrap();

        let (cfg, warn) = apply_init_lua(Config::default(), dir.path());
        assert!(warn.is_none(), "unexpected Lua warning: {warn:?}");
        assert_eq!(cfg.theme.name, "kanagawa-wave");
        assert!(cfg.theme.colors.is_empty());
        assert!(cfg.tools.is_empty());
        assert!(cfg.keybindings.is_empty());
    }

    #[test]
    #[serial]
    fn lua_overlay_cache_avoids_recreating_vm_and_invalidates_on_edit_or_module_change() {
        invalidate_lua_cache();
        let dir = tempfile::tempdir().unwrap();
        let lua_dir = dir.path().join("lua");
        fs::create_dir_all(&lua_dir).unwrap();
        fs::write(lua_dir.join("palette.lua"), r#"return "kanagawa-wave""#).unwrap();
        fs::write(
            dir.path().join("init.lua"),
            r##"
local gato = require("gato")
local theme_name = require("palette")
gato.setup({
    theme = theme_name,
    default_profile = gato.env("GATO_CACHE_TEST_PROF", "main"),
})
"##,
        )
        .unwrap();

        let _env = EnvGuard::unset(&["GATO_CACHE_TEST_PROF"]);
        let before = LUA_VM_EVAL_COUNT.load(Ordering::Relaxed);
        let (cfg1, warn1) = apply_init_lua(Config::default(), dir.path());
        assert!(warn1.is_none());
        assert_eq!(cfg1.theme.name, "kanagawa-wave");
        assert_eq!(cfg1.default_profile, "main");
        assert_eq!(LUA_VM_EVAL_COUNT.load(Ordering::Relaxed), before + 1);

        // Repeated calls with unchanged files + env must NOT spin up another Lua VM.
        for _ in 0..5 {
            let (cfg, warn) = apply_init_lua(Config::default(), dir.path());
            assert!(warn.is_none());
            assert_eq!(cfg.theme.name, "kanagawa-wave");
            assert_eq!(cfg.default_profile, "main");
        }
        assert_eq!(
            LUA_VM_EVAL_COUNT.load(Ordering::Relaxed),
            before + 1,
            "unchanged init.lua must hit cache without creating a new Lua VM"
        );

        // Editing a required module under `lua/` invalidates immediately (live reload).
        fs::write(lua_dir.join("palette.lua"), r#"return "dracula""#).unwrap();
        let (cfg2, warn2) = apply_init_lua(Config::default(), dir.path());
        assert!(warn2.is_none());
        assert_eq!(cfg2.theme.name, "dracula");
        assert_eq!(LUA_VM_EVAL_COUNT.load(Ordering::Relaxed), before + 2);

        // Changing a queried env var invalidates immediately.
        let _env2 = EnvGuard::set(&[("GATO_CACHE_TEST_PROF", "work")]);
        let (cfg3, warn3) = apply_init_lua(Config::default(), dir.path());
        assert!(warn3.is_none());
        assert_eq!(cfg3.default_profile, "work");
        assert_eq!(LUA_VM_EVAL_COUNT.load(Ordering::Relaxed), before + 3);
    }
}
