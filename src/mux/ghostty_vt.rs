//! Runtime dynamic FFI bindings for `libghostty-vt` (Ghostty's standalone C ABI
//! virtual terminal engine).
//!
//! Uses `libc::dlopen` / `libc::dlsym` on Unix so `gato` compiles 100% offline
//! with zero C headers or link-time shared library requirements, and seamlessly
//! activates `libghostty-vt` at runtime whenever `libghostty-vt.{dylib,so}` is
//! present on the host. If the library is absent or its ABI check fails,
//! callers transparently fall back to [`crate::mux::vt_backend::Vt100Backend`].

use std::path::PathBuf;

use crate::mux::vt_backend::{VtBackend, VtCursor, VtEffects, VtModes};

/// Return the resolved path/name of the loaded `libghostty-vt` shared library
/// if available and ABI-compatible on this machine, or `None` otherwise.
pub fn probe_ghostty_vt_library() -> Option<String> {
    #[cfg(unix)]
    {
        unix_ffi::loaded_api().map(|api| api.library_path.clone())
    }
    #[cfg(not(unix))]
    {
        None
    }
}

/// Attempt to instantiate a `libghostty-vt`-backed [`VtBackend`].
///
/// Returns `None` if `libghostty-vt` is not installed locally, fails to load,
/// or fails its runtime ABI sanity probe.
pub fn try_create_ghostty_backend(
    cols: u16,
    rows: u16,
    scrollback_lines: usize,
) -> Option<Box<dyn VtBackend>> {
    #[cfg(unix)]
    {
        unix_ffi::GhosttyVtBackend::try_new(cols, rows, scrollback_lines)
            .map(|b| Box::new(b) as Box<dyn VtBackend>)
    }
    #[cfg(not(unix))]
    {
        let _ = (cols, rows, scrollback_lines);
        None
    }
}

/// Platform shared library filename for `libghostty-vt`.
pub(crate) fn platform_library_filename() -> &'static str {
    #[cfg(target_os = "macos")]
    {
        "libghostty-vt.dylib"
    }
    #[cfg(not(target_os = "macos"))]
    {
        "libghostty-vt.so"
    }
}

/// Ordered list of filesystem paths to probe for `libghostty-vt`.
pub(crate) fn candidate_library_paths() -> Vec<PathBuf> {
    let filename = platform_library_filename();
    let mut paths = Vec::new();

    // 1. Explicit override via environment variable.
    if let Ok(explicit) = std::env::var("GATO_LIBGHOSTTY_VT") {
        let trimmed = explicit.trim();
        if !trimmed.is_empty() {
            paths.push(PathBuf::from(trimmed));
        }
    }

    // 2. Bundled alongside the running `gato` binary (`<exe_dir>/` and `../lib/`).
    if let Ok(exe) = std::env::current_exe() {
        if let Some(exe_dir) = exe.parent() {
            paths.push(exe_dir.join(filename));
            if let Some(parent) = exe_dir.parent() {
                paths.push(parent.join("lib").join(filename));
            }
        }
    }

    // 3. Standard system / package-manager library directories.
    #[cfg(target_os = "macos")]
    {
        paths.push(PathBuf::from("/opt/homebrew/lib").join(filename));
        paths.push(PathBuf::from("/usr/local/lib").join(filename));
    }
    #[cfg(all(unix, not(target_os = "macos")))]
    {
        paths.push(PathBuf::from("/usr/local/lib").join(filename));
        paths.push(PathBuf::from("/usr/lib").join(filename));
        paths.push(PathBuf::from("/usr/lib64").join(filename));
    }

    // 4. Per-user install prefix (`scripts/install-libghostty-vt.sh` default).
    if let Some(home) = dirs::home_dir() {
        paths.push(home.join(".local").join("lib").join(filename));
    }

    // 5. Bare library name so dynamic linker search paths (`DYLD_LIBRARY_PATH`,
    //    `LD_LIBRARY_PATH`, rpath) are also honored.
    paths.push(PathBuf::from(filename));

    paths
}

/// Pack a DEC private mode number into a `GhosttyMode` (`uint16_t`).
///
/// In `ghostty/vt/modes.h`, bit 15 distinguishes ANSI (`1`) vs DEC private
/// (`0`) modes, and bits 0..14 hold the mode number.
#[inline]
pub(crate) const fn ghostty_mode_dec(mode: u16) -> u16 {
    mode & 0x7fff
}

/// Combine DEC alternate-screen mode queries (`?1049`, `?1047`, `?47`) using
/// logical OR whenever at least one query succeeded, falling back to `fallback`
/// only if every query failed.
#[inline]
pub(crate) fn combine_alt_screen_modes(
    m1049: Option<bool>,
    m1047: Option<bool>,
    m47: Option<bool>,
    fallback: bool,
) -> bool {
    if m1049.is_none() && m1047.is_none() && m47.is_none() {
        return fallback;
    }
    m1049.unwrap_or(false) || m1047.unwrap_or(false) || m47.unwrap_or(false)
}

/// Select which `ghostty_terminal_new` C ABI signature to bind based on the
/// library's reported `GHOSTTY_BUILD_INFO_VERSION_MAJOR`:
/// - `Some(major)` with `major >= 1`: 1.0+ 4-arg `(alloc, out, cols, rows)` ABI.
/// - `Some(0)` or `None` (no `ghostty_build_info` symbol): pre-1.0 3-arg
///   `(alloc, out, GhosttyTerminalOptions)` ABI.
///
/// Selecting the ABI from version metadata BEFORE calling `ghostty_terminal_new`
/// prevents invoking a mismatched C calling convention (UB/crash).
#[inline]
pub(crate) const fn select_terminal_new_abi_is_v1(build_info_major: Option<usize>) -> bool {
    matches!(build_info_major, Some(major) if major >= 1)
}

/// Coarse classification of terminal query replies so `GhosttyVtBackend` does
/// not duplicate DSR/DA/DECRPM replies emitted by `libghostty-vt` while still
/// keeping custom replies (such as OSC 7501 or theme-matched OSC 10/11/12).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ReplyKind {
    DsrOk,
    Cpr,
    DecXcpr,
    Da1,
    Da2,
    Decrpm,
    Xtwinops,
    KittyKeyboard,
    Osc10,
    Osc11,
    Osc12,
    Osc7501,
    Xtgettcap,
    Other,
}

fn classify_reply(reply: &[u8]) -> ReplyKind {
    if reply == b"\x1b[0n" {
        ReplyKind::DsrOk
    } else if reply.starts_with(b"\x1b[?") && reply.ends_with(b"R") {
        ReplyKind::DecXcpr
    } else if reply.starts_with(b"\x1b[") && reply.ends_with(b"R") {
        ReplyKind::Cpr
    } else if reply.starts_with(b"\x1b[?") && reply.ends_with(b"c") {
        ReplyKind::Da1
    } else if reply.starts_with(b"\x1b[>") && reply.ends_with(b"c") {
        ReplyKind::Da2
    } else if reply.starts_with(b"\x1b[") && reply.ends_with(b"$y") {
        ReplyKind::Decrpm
    } else if reply.starts_with(b"\x1b[8;") && reply.ends_with(b"t") {
        ReplyKind::Xtwinops
    } else if reply.starts_with(b"\x1b[?") && reply.ends_with(b"u") {
        ReplyKind::KittyKeyboard
    } else if reply.starts_with(b"\x1b]10;") {
        ReplyKind::Osc10
    } else if reply.starts_with(b"\x1b]11;") {
        ReplyKind::Osc11
    } else if reply.starts_with(b"\x1b]12;") {
        ReplyKind::Osc12
    } else if reply.starts_with(b"\x1b]7501;") {
        ReplyKind::Osc7501
    } else if reply.starts_with(b"\x1bP1+r") || reply.starts_with(b"\x1bP0+r") {
        ReplyKind::Xtgettcap
    } else {
        ReplyKind::Other
    }
}

fn decrpm_mode_key(reply: &[u8]) -> Option<&[u8]> {
    let body = reply.strip_prefix(b"\x1b[")?.strip_suffix(b"$y")?;
    let semi = body.iter().position(|&b| b == b';')?;
    Some(&body[..semi])
}

fn xtgettcap_cap_key(reply: &[u8]) -> Option<&[u8]> {
    let body = reply
        .strip_prefix(b"\x1bP1+r")
        .or_else(|| reply.strip_prefix(b"\x1bP0+r"))?
        .strip_suffix(b"\x1b\\")?;
    let end = body.iter().position(|&b| b == b'=').unwrap_or(body.len());
    Some(&body[..end])
}

pub(crate) fn reply_kind_already_present(existing: &[Vec<u8>], candidate: &[u8]) -> bool {
    let kind = classify_reply(candidate);
    match kind {
        ReplyKind::Other => existing.iter().any(|e| e == candidate),
        ReplyKind::Decrpm => {
            let key = decrpm_mode_key(candidate);
            existing.iter().any(|e| decrpm_mode_key(e) == key)
        }
        ReplyKind::Xtgettcap => {
            let key = xtgettcap_cap_key(candidate);
            existing.iter().any(|e| xtgettcap_cap_key(e) == key)
        }
        _ => existing.iter().any(|e| classify_reply(e) == kind),
    }
}

#[cfg(unix)]
mod unix_ffi {
    use super::*;
    use std::ffi::{c_char, c_int, c_void, CString};
    use std::sync::OnceLock;

    // --- libghostty-vt C ABI definitions (<ghostty/vt/*.h>) ---

    type GhosttyResult = c_int;
    type GhosttyTerminal = *mut c_void;
    type GhosttyFormatter = *mut c_void;
    type GhosttyAllocator = c_void;
    pub(super) type GhosttyMode = u16;

    const GHOSTTY_SUCCESS: GhosttyResult = 0;

    // GhosttyBuildInfo (<ghostty/vt/build_info.h>)
    const GHOSTTY_BUILD_INFO_VERSION_MAJOR: c_int = 6;

    // GhosttyTerminalData (<ghostty/vt/terminal.h>)
    const GHOSTTY_TERMINAL_DATA_COLS: c_int = 1;
    const GHOSTTY_TERMINAL_DATA_ROWS: c_int = 2;

    // GhosttyTerminalOption (<ghostty/vt/terminal.h>)
    const GHOSTTY_TERMINAL_OPT_USERDATA: c_int = 1;
    const GHOSTTY_TERMINAL_OPT_WRITE_PTY: c_int = 2;

    // GhosttyFormatterOption (<ghostty/vt/formatter.h>)
    const GHOSTTY_FORMATTER_OPT_EMIT: c_int = 1;
    const GHOSTTY_FORMATTER_OPT_TRIM: c_int = 3;

    // GhosttyFormatterFormat (<ghostty/vt/formatter.h>)
    const GHOSTTY_FORMATTER_FORMAT_PLAIN: c_int = 0;
    const GHOSTTY_FORMATTER_FORMAT_VT: c_int = 1;

    // DEC private modes used by `ghostty_terminal_mode_get`
    const MODE_APP_CURSOR: GhosttyMode = ghostty_mode_dec(1);
    const MODE_CURSOR_VISIBLE: GhosttyMode = ghostty_mode_dec(25);
    const MODE_MOUSE_X10: GhosttyMode = ghostty_mode_dec(1000);
    const MODE_MOUSE_BUTTON: GhosttyMode = ghostty_mode_dec(1002);
    const MODE_MOUSE_ANY: GhosttyMode = ghostty_mode_dec(1003);
    const MODE_MOUSE_SGR: GhosttyMode = ghostty_mode_dec(1006);
    const MODE_ALT_SCREEN_1049: GhosttyMode = ghostty_mode_dec(1049);
    const MODE_ALT_SCREEN_1047: GhosttyMode = ghostty_mode_dec(1047);
    const MODE_ALT_SCREEN_47: GhosttyMode = ghostty_mode_dec(47);
    const MODE_BRACKETED_PASTE: GhosttyMode = ghostty_mode_dec(2004);
    const MODE_SYNC_OUTPUT: GhosttyMode = ghostty_mode_dec(2026);

    /// Pre-1.0 C `GhosttyTerminalOptions` (`ghostty/vt/terminal.h`).
    #[repr(C)]
    #[derive(Clone, Copy)]
    pub(super) struct GhosttyTerminalOptions {
        cols: u16,
        rows: u16,
        max_scrollback: usize,
    }

    type WritePtyCb = unsafe extern "C" fn(
        terminal: GhosttyTerminal,
        userdata: *mut c_void,
        data: *const u8,
        len: usize,
    );

    /// `ghostty_build_info(data, out)` (<ghostty/vt/build_info.h>).
    type FnBuildInfo = unsafe extern "C" fn(data: c_int, out: *mut c_void) -> GhosttyResult;

    /// `libghostty-vt` 1.0+ signature: `ghostty_terminal_new(alloc, out, cols, rows)`.
    pub(super) type FnTerminalNewV1 = unsafe extern "C" fn(
        alloc: *const GhosttyAllocator,
        out: *mut GhosttyTerminal,
        cols: u16,
        rows: u16,
    ) -> GhosttyResult;

    /// Pre-1.0 signature: `ghostty_terminal_new(alloc, out, opts)`.
    pub(super) type FnTerminalNewLegacy = unsafe extern "C" fn(
        alloc: *const GhosttyAllocator,
        out: *mut GhosttyTerminal,
        opts: GhosttyTerminalOptions,
    ) -> GhosttyResult;

    #[derive(Clone, Copy)]
    enum TerminalNewAbi {
        V1(FnTerminalNewV1),
        Legacy(FnTerminalNewLegacy),
    }

    type FnTerminalFree = unsafe extern "C" fn(term: GhosttyTerminal);
    type FnTerminalVtWrite =
        unsafe extern "C" fn(term: GhosttyTerminal, data: *const u8, len: usize);
    type FnTerminalResize = unsafe extern "C" fn(
        term: GhosttyTerminal,
        cols: u16,
        rows: u16,
        cell_width_px: u32,
        cell_height_px: u32,
    ) -> GhosttyResult;
    type FnTerminalGet =
        unsafe extern "C" fn(term: GhosttyTerminal, data: c_int, out: *mut c_void) -> GhosttyResult;
    type FnTerminalSet = unsafe extern "C" fn(
        term: GhosttyTerminal,
        opt: c_int,
        value: *const c_void,
    ) -> GhosttyResult;
    /// Use `*mut u8` rather than `*mut bool` across FFI so an unexpected
    /// non-0/1 byte from C can never trigger Rust `bool` validity UB.
    type FnTerminalModeGet = unsafe extern "C" fn(
        term: GhosttyTerminal,
        mode: GhosttyMode,
        out: *mut u8,
    ) -> GhosttyResult;

    type FnFormatterTerminalNew = unsafe extern "C" fn(
        alloc: *const GhosttyAllocator,
        out: *mut GhosttyFormatter,
        term: GhosttyTerminal,
    ) -> GhosttyResult;
    type FnFormatterSet = unsafe extern "C" fn(
        fmt: GhosttyFormatter,
        opt: c_int,
        value: *const c_void,
    ) -> GhosttyResult;
    type FnFormatterFormatAlloc = unsafe extern "C" fn(
        fmt: GhosttyFormatter,
        alloc: *const GhosttyAllocator,
        out_ptr: *mut *mut u8,
        out_len: *mut usize,
    ) -> GhosttyResult;
    type FnFormatterFree = unsafe extern "C" fn(fmt: GhosttyFormatter);
    type FnFree = unsafe extern "C" fn(alloc: *const GhosttyAllocator, ptr: *mut u8, len: usize);

    pub(super) struct GhosttyVtApi {
        pub(super) library_path: String,
        _handle: *mut c_void,
        terminal_new: TerminalNewAbi,
        terminal_free: FnTerminalFree,
        terminal_vt_write: FnTerminalVtWrite,
        terminal_resize: FnTerminalResize,
        terminal_get: FnTerminalGet,
        terminal_set: Option<FnTerminalSet>,
        terminal_mode_get: Option<FnTerminalModeGet>,
        formatter_terminal_new: FnFormatterTerminalNew,
        formatter_set: FnFormatterSet,
        formatter_format_alloc: FnFormatterFormatAlloc,
        formatter_free: FnFormatterFree,
        ghostty_free: FnFree,
    }

    impl GhosttyVtApi {
        unsafe fn create_terminal(
            &self,
            cols: u16,
            rows: u16,
            max_scrollback: usize,
        ) -> Option<GhosttyTerminal> {
            let mut term: GhosttyTerminal = std::ptr::null_mut();
            let rc = match self.terminal_new {
                TerminalNewAbi::V1(f) => f(std::ptr::null(), &mut term, cols, rows),
                TerminalNewAbi::Legacy(f) => f(
                    std::ptr::null(),
                    &mut term,
                    GhosttyTerminalOptions {
                        cols,
                        rows,
                        max_scrollback,
                    },
                ),
            };
            if rc == GHOSTTY_SUCCESS && !term.is_null() {
                Some(term)
            } else {
                None
            }
        }
    }

    // SAFETY: Function pointers loaded from a permanently-resident dlopen
    // handle are immutable and thread-safe to share across threads.
    unsafe impl Send for GhosttyVtApi {}
    unsafe impl Sync for GhosttyVtApi {}

    static LOADED_API: OnceLock<Option<GhosttyVtApi>> = OnceLock::new();

    pub(super) fn loaded_api() -> Option<&'static GhosttyVtApi> {
        LOADED_API.get_or_init(try_load_api).as_ref()
    }

    /// RAII guard guaranteeing `ghostty_terminal_free` runs on early return or panic.
    struct TerminalGuard<'a> {
        api: &'a GhosttyVtApi,
        term: GhosttyTerminal,
    }

    impl<'a> TerminalGuard<'a> {
        fn new(api: &'a GhosttyVtApi, term: GhosttyTerminal) -> Self {
            Self { api, term }
        }

        fn into_raw(mut self) -> GhosttyTerminal {
            let term = self.term;
            self.term = std::ptr::null_mut();
            term
        }
    }

    impl Drop for TerminalGuard<'_> {
        fn drop(&mut self) {
            if !self.term.is_null() {
                // SAFETY: `self.term` was created by `terminal_new` and is freed once.
                unsafe {
                    (self.api.terminal_free)(self.term);
                }
                self.term = std::ptr::null_mut();
            }
        }
    }

    /// RAII guard guaranteeing `ghostty_formatter_free` runs on panic or early return.
    struct FormatterGuard<'a> {
        api: &'a GhosttyVtApi,
        fmt: GhosttyFormatter,
    }

    impl Drop for FormatterGuard<'_> {
        fn drop(&mut self) {
            if !self.fmt.is_null() {
                // SAFETY: `self.fmt` was created by `formatter_terminal_new` and freed once.
                unsafe {
                    (self.api.formatter_free)(self.fmt);
                }
                self.fmt = std::ptr::null_mut();
            }
        }
    }

    /// RAII guard guaranteeing `ghostty_free` runs even if copying into Rust panics.
    struct GhosttyBufGuard<'a> {
        api: &'a GhosttyVtApi,
        ptr: *mut u8,
        len: usize,
    }

    impl Drop for GhosttyBufGuard<'_> {
        fn drop(&mut self) {
            if !self.ptr.is_null() {
                // SAFETY: `self.ptr`/`self.len` were returned by `formatter_format_alloc`.
                unsafe {
                    (self.api.ghostty_free)(std::ptr::null(), self.ptr, self.len);
                }
                self.ptr = std::ptr::null_mut();
            }
        }
    }

    unsafe fn load_sym<T: Copy>(handle: *mut c_void, name: &[u8]) -> Option<T> {
        const {
            assert!(
                std::mem::size_of::<T>() == std::mem::size_of::<*mut c_void>(),
                "load_sym target must be pointer-sized"
            );
            assert!(
                std::mem::align_of::<T>() <= std::mem::align_of::<*mut c_void>(),
                "load_sym target alignment exceeds pointer alignment"
            );
        }
        let c_name = CString::new(name).ok()?;
        let ptr = libc::dlsym(handle, c_name.as_ptr());
        if ptr.is_null() {
            return None;
        }
        Some(std::mem::transmute_copy::<*mut c_void, T>(&ptr))
    }

    fn try_load_api() -> Option<GhosttyVtApi> {
        for path in candidate_library_paths() {
            let path_str = path.to_string_lossy().into_owned();
            // Skip explicit filesystem paths that obviously don't exist before
            // invoking `dlopen` (keep bare filenames so dyld/ld can search).
            if path.is_absolute() && !path.exists() {
                continue;
            }
            let Ok(c_path) = CString::new(path_str.as_bytes()) else {
                continue;
            };

            // SAFETY: Standard POSIX `dlopen` call with valid NUL-terminated path.
            let handle = unsafe {
                libc::dlopen(
                    c_path.as_ptr() as *const c_char,
                    libc::RTLD_NOW | libc::RTLD_LOCAL,
                )
            };
            if handle.is_null() {
                continue;
            }

            // SAFETY: Resolve required and optional `libghostty-vt` C ABI symbols.
            // Determine the `ghostty_terminal_new` ABI via `ghostty_build_info`
            // BEFORE calling `ghostty_terminal_new` so we never invoke a mismatched
            // C calling convention (4-arg vs 3-arg struct-by-value).
            let resolved = unsafe {
                let build_info: Option<FnBuildInfo> = load_sym(handle, b"ghostty_build_info");
                let major_version = build_info.and_then(|f| {
                    let mut major: usize = 0;
                    let rc = f(
                        GHOSTTY_BUILD_INFO_VERSION_MAJOR,
                        (&mut major as *mut usize).cast::<c_void>(),
                    );
                    (rc == GHOSTTY_SUCCESS).then_some(major)
                });
                let use_v1_abi = select_terminal_new_abi_is_v1(major_version);
                let terminal_new: Option<TerminalNewAbi> = if use_v1_abi {
                    load_sym::<FnTerminalNewV1>(handle, b"ghostty_terminal_new")
                        .map(TerminalNewAbi::V1)
                } else {
                    load_sym::<FnTerminalNewLegacy>(handle, b"ghostty_terminal_new")
                        .map(TerminalNewAbi::Legacy)
                };
                let terminal_free: Option<FnTerminalFree> =
                    load_sym(handle, b"ghostty_terminal_free");
                let terminal_vt_write: Option<FnTerminalVtWrite> =
                    load_sym(handle, b"ghostty_terminal_vt_write");
                let terminal_resize: Option<FnTerminalResize> =
                    load_sym(handle, b"ghostty_terminal_resize");
                let terminal_get: Option<FnTerminalGet> = load_sym(handle, b"ghostty_terminal_get");
                let terminal_set: Option<FnTerminalSet> = load_sym(handle, b"ghostty_terminal_set");
                let terminal_mode_get: Option<FnTerminalModeGet> =
                    load_sym(handle, b"ghostty_terminal_mode_get");
                let formatter_terminal_new: Option<FnFormatterTerminalNew> =
                    load_sym(handle, b"ghostty_formatter_terminal_new");
                let formatter_set: Option<FnFormatterSet> =
                    load_sym(handle, b"ghostty_formatter_set");
                let formatter_format_alloc: Option<FnFormatterFormatAlloc> =
                    load_sym(handle, b"ghostty_formatter_format_alloc");
                let formatter_free: Option<FnFormatterFree> =
                    load_sym(handle, b"ghostty_formatter_free");
                let ghostty_free: Option<FnFree> = load_sym(handle, b"ghostty_free");

                match (
                    terminal_new,
                    terminal_free,
                    terminal_vt_write,
                    terminal_resize,
                    terminal_get,
                    formatter_terminal_new,
                    formatter_set,
                    formatter_format_alloc,
                    formatter_free,
                    ghostty_free,
                ) {
                    (
                        Some(terminal_new),
                        Some(terminal_free),
                        Some(terminal_vt_write),
                        Some(terminal_resize),
                        Some(terminal_get),
                        Some(formatter_terminal_new),
                        Some(formatter_set),
                        Some(formatter_format_alloc),
                        Some(formatter_free),
                        Some(ghostty_free),
                    ) => Some(GhosttyVtApi {
                        library_path: path_str.clone(),
                        _handle: handle,
                        terminal_new,
                        terminal_free,
                        terminal_vt_write,
                        terminal_resize,
                        terminal_get,
                        terminal_set,
                        terminal_mode_get,
                        formatter_terminal_new,
                        formatter_set,
                        formatter_format_alloc,
                        formatter_free,
                        ghostty_free,
                    }),
                    _ => None,
                }
            };

            if let Some(api) = resolved {
                let abi_label = match api.terminal_new {
                    TerminalNewAbi::V1(_) => "v1",
                    TerminalNewAbi::Legacy(_) => "legacy-opts",
                };
                if abi_smoke_check(&api) {
                    tracing::info!(
                        path = %api.library_path,
                        abi = abi_label,
                        "loaded libghostty-vt dynamically"
                    );
                    return Some(api);
                }
                tracing::warn!(
                    path = %path_str,
                    abi = abi_label,
                    "loaded libghostty-vt failed ABI smoke check; skipping"
                );
            }

            // SAFETY: Close unused handle on symbol mismatch or failed ABI check.
            unsafe {
                libc::dlclose(handle);
            }
        }
        None
    }

    fn query_term_dims(api: &GhosttyVtApi, term: GhosttyTerminal) -> Option<(u16, u16)> {
        let mut cols: u16 = 0;
        let mut rows: u16 = 0;
        // SAFETY: Valid initialized terminal handle and output pointers.
        let rc_c = unsafe {
            (api.terminal_get)(
                term,
                GHOSTTY_TERMINAL_DATA_COLS,
                (&mut cols as *mut u16).cast::<c_void>(),
            )
        };
        let rc_r = unsafe {
            (api.terminal_get)(
                term,
                GHOSTTY_TERMINAL_DATA_ROWS,
                (&mut rows as *mut u16).cast::<c_void>(),
            )
        };
        if rc_c == GHOSTTY_SUCCESS && rc_r == GHOSTTY_SUCCESS {
            Some((cols, rows))
        } else {
            None
        }
    }

    fn format_terminal_raw(
        api: &GhosttyVtApi,
        term: GhosttyTerminal,
        format: c_int,
        trim: bool,
    ) -> Option<Vec<u8>> {
        let mut fmt: GhosttyFormatter = std::ptr::null_mut();
        // SAFETY: Valid terminal handle; `FormatterGuard` frees `fmt` on every path.
        let rc = unsafe { (api.formatter_terminal_new)(std::ptr::null(), &mut fmt, term) };
        if rc != GHOSTTY_SUCCESS || fmt.is_null() {
            return None;
        }
        let fmt_guard = FormatterGuard { api, fmt };

        // SAFETY: Valid formatter handle and initialized option values.
        unsafe {
            if (api.formatter_set)(
                fmt_guard.fmt,
                GHOSTTY_FORMATTER_OPT_EMIT,
                (&format as *const c_int).cast::<c_void>(),
            ) != GHOSTTY_SUCCESS
            {
                return None;
            }
            if (api.formatter_set)(
                fmt_guard.fmt,
                GHOSTTY_FORMATTER_OPT_TRIM,
                (&trim as *const bool).cast::<c_void>(),
            ) != GHOSTTY_SUCCESS
            {
                return None;
            }
            let mut ptr: *mut u8 = std::ptr::null_mut();
            let mut len: usize = 0;
            let frc =
                (api.formatter_format_alloc)(fmt_guard.fmt, std::ptr::null(), &mut ptr, &mut len);
            if frc != GHOSTTY_SUCCESS {
                return None;
            }
            if len == 0 {
                let _buf_guard = GhosttyBufGuard { api, ptr, len };
                return Some(Vec::new());
            }
            if ptr.is_null() {
                return None;
            }
            let _buf_guard = GhosttyBufGuard { api, ptr, len };
            let slice = std::slice::from_raw_parts(ptr, len);
            Some(slice.to_vec())
        }
    }

    /// Create and exercise a tiny terminal instance across `terminal_new`,
    /// `terminal_get(COLS/ROWS)`, `terminal_vt_write`, `terminal_mode_get`,
    /// `formatter_*` + `ghostty_free`, and `terminal_resize` before trusting
    /// a dynamically loaded `.dylib`/`.so` for live panes.
    fn abi_smoke_check(api: &GhosttyVtApi) -> bool {
        // SAFETY: Probing C ABI with valid dimensions and pointers.
        let Some(term) = (unsafe { api.create_terminal(20, 5, 4096) }) else {
            return false;
        };
        let guard = TerminalGuard::new(api, term);

        if query_term_dims(api, guard.term) != Some((20, 5)) {
            return false;
        }

        // Exercise VT input + DEC private mode query (`?2004h` bracketed paste).
        let probe = b"ok\x1b[?2004h";
        // SAFETY: Valid initialized terminal and byte slice.
        unsafe {
            (api.terminal_vt_write)(guard.term, probe.as_ptr(), probe.len());
        }
        if let Some(mode_get) = api.terminal_mode_get {
            let mut raw: u8 = 0;
            // SAFETY: Valid terminal handle and `u8` output pointer.
            let mrc = unsafe { mode_get(guard.term, MODE_BRACKETED_PASTE, &mut raw) };
            if mrc != GHOSTTY_SUCCESS || raw == 0 {
                return false;
            }
        }

        // Exercise formatter create/set/format_alloc/free and `ghostty_free`.
        let Some(plain) =
            format_terminal_raw(api, guard.term, GHOSTTY_FORMATTER_FORMAT_PLAIN, true)
        else {
            return false;
        };
        if !String::from_utf8_lossy(&plain).contains("ok") {
            return false;
        }

        // Exercise resize and confirm updated dimensions.
        // SAFETY: Valid terminal handle and non-zero geometry.
        let rrc = unsafe { (api.terminal_resize)(guard.term, 40, 10, 8, 16) };
        if rrc != GHOSTTY_SUCCESS || query_term_dims(api, guard.term) != Some((40, 10)) {
            return false;
        }

        true
    }

    struct WritePtySink {
        pending: Vec<Vec<u8>>,
    }

    unsafe extern "C" fn write_pty_trampoline(
        _terminal: GhosttyTerminal,
        userdata: *mut c_void,
        data: *const u8,
        len: usize,
    ) {
        if userdata.is_null() || data.is_null() || len == 0 {
            return;
        }
        // SAFETY: `userdata` is a raw `*mut WritePtySink` allocated via
        // `Box::into_raw` with no aliasing Rust references live during
        // `terminal_vt_write`.
        let sink = &mut *(userdata.cast::<WritePtySink>());
        let slice = std::slice::from_raw_parts(data, len);
        sink.pending.push(slice.to_vec());
    }

    /// Virtual terminal backend powered by `libghostty-vt` via runtime `dlopen`.
    ///
    /// Owns `GhosttyTerminal` and raw `*mut WritePtySink` exclusively (`Send`,
    /// `!Sync`) so callers synchronize via their outer `Mutex<Box<dyn VtBackend>>`
    /// with zero nested locking.
    pub struct GhosttyVtBackend {
        api: &'static GhosttyVtApi,
        term: GhosttyTerminal,
        /// Heap-allocated sink registered as `GHOSTTY_TERMINAL_OPT_USERDATA`
        /// via `Box::into_raw` so no `Box` `noalias` / Stacked Borrows conflict
        /// occurs when `write_pty_trampoline` mutates it during FFI callbacks.
        write_sink: *mut WritePtySink,
        cols: u16,
        rows: u16,
        /// Shadow parser used for cursor/title/history/ANSI-row extraction when
        /// a loaded `libghostty-vt` build does not expose every inspection key,
        /// while `GhosttyTerminal` remains authoritative for VT parsing, reflow,
        /// mode queries, and `FORMAT_VT` / `FORMAT_PLAIN` snapshots.
        shadow: crate::mux::vt_backend::Vt100Backend,
    }

    // SAFETY: `GhosttyVtBackend` has unique ownership of `term` and `write_sink`
    // and is `!Sync`, so moving it between threads is sound.
    unsafe impl Send for GhosttyVtBackend {}

    impl Drop for GhosttyVtBackend {
        fn drop(&mut self) {
            if !self.term.is_null() {
                // Disarm callback pointers before freeing `term`, then free
                // `term` BEFORE reclaiming `write_sink`.
                if let Some(set_fn) = self.api.terminal_set {
                    // SAFETY: Clearing callback & userdata pointers on valid `term`.
                    unsafe {
                        let _ = set_fn(self.term, GHOSTTY_TERMINAL_OPT_WRITE_PTY, std::ptr::null());
                        let _ = set_fn(self.term, GHOSTTY_TERMINAL_OPT_USERDATA, std::ptr::null());
                    }
                }
                // SAFETY: `self.term` was created by `terminal_new` and is freed once.
                unsafe {
                    (self.api.terminal_free)(self.term);
                }
                self.term = std::ptr::null_mut();
            }
            if !self.write_sink.is_null() {
                // SAFETY: `self.term` is already freed so no C callback can
                // reference `write_sink`; reclaim the `Box::into_raw` allocation.
                unsafe {
                    drop(Box::from_raw(self.write_sink));
                }
                self.write_sink = std::ptr::null_mut();
            }
        }
    }

    impl GhosttyVtBackend {
        pub(super) fn try_new(cols: u16, rows: u16, scrollback_lines: usize) -> Option<Self> {
            let api = loaded_api()?;
            let cols = cols.max(1);
            let rows = rows.max(1);
            // `GhosttyTerminalOptions.max_scrollback` (legacy ABI) is a byte budget.
            let scrollback_bytes = scrollback_lines
                .saturating_mul(usize::from(cols.max(80)))
                .saturating_mul(16)
                .clamp(64 * 1024, 64 * 1024 * 1024);

            // SAFETY: Valid dimensions; `TerminalGuard` frees `term` on any early exit.
            let term = unsafe { api.create_terminal(cols, rows, scrollback_bytes) }?;
            let term_guard = TerminalGuard::new(api, term);

            let shadow = crate::mux::vt_backend::Vt100Backend::new(cols, rows, scrollback_lines);
            let write_sink = Box::into_raw(Box::new(WritePtySink {
                pending: Vec::new(),
            }));

            if let Some(set_fn) = api.terminal_set {
                let ud_ptr = write_sink.cast::<c_void>();
                let cb: WritePtyCb = write_pty_trampoline;
                // SAFETY: `write_sink` is raw heap memory freed in `Drop` AFTER
                // `terminal_free`; no Rust `&mut` aliases exist during FFI calls.
                unsafe {
                    let _ = set_fn(term_guard.term, GHOSTTY_TERMINAL_OPT_USERDATA, ud_ptr);
                    let _ = set_fn(
                        term_guard.term,
                        GHOSTTY_TERMINAL_OPT_WRITE_PTY,
                        (cb as *const ()).cast::<c_void>(),
                    );
                }
            }

            Some(Self {
                api,
                term: term_guard.into_raw(),
                write_sink,
                cols,
                rows,
                shadow,
            })
        }

        fn query_mode(&self, mode: GhosttyMode) -> Option<bool> {
            let f = self.api.terminal_mode_get?;
            let mut raw: u8 = 0;
            // SAFETY: Valid `self.term` and output `u8` pointer (avoids Rust `bool` UB).
            let rc = unsafe { f(self.term, mode, &mut raw) };
            if rc == GHOSTTY_SUCCESS {
                Some(raw != 0)
            } else {
                None
            }
        }
    }

    impl VtBackend for GhosttyVtBackend {
        fn process(&mut self, bytes: &[u8]) -> VtEffects {
            if bytes.is_empty() {
                return VtEffects::default();
            }

            // Feed libghostty-vt first so it processes VT queries & updates grid/reflow.
            // SAFETY: `self.term` is valid; no Rust reference to `*self.write_sink`
            // exists during this FFI call, so `write_pty_trampoline` has exclusive access.
            unsafe {
                (self.api.terminal_vt_write)(self.term, bytes.as_ptr(), bytes.len());
            }
            // SAFETY: `terminal_vt_write` has returned, so C no longer accesses `write_sink`.
            let ghostty_writes = unsafe { std::mem::take(&mut (*self.write_sink).pending) };

            let mut effects = self.shadow.process(bytes);
            // Prefer libghostty-vt's own `WRITE_PTY` responses when it emitted any
            // (avoid sending duplicate DSR/DA replies to the PTY), while preserving
            // protocol replies that libghostty-vt does not synthesize (e.g. OSC 7501
            // capability replies, theme-matched OSC 10/11/12, DECRQM, XTGETTCAP).
            if !ghostty_writes.is_empty() {
                let mut merged = ghostty_writes;
                for reply in effects.write_pty {
                    if !reply_kind_already_present(&merged, &reply) {
                        merged.push(reply);
                    }
                }
                effects.write_pty = merged;
            }
            effects
        }

        fn resize(&mut self, cols: u16, rows: u16) {
            let cols = cols.max(1);
            let rows = rows.max(1);
            if cols == self.cols && rows == self.rows {
                return;
            }
            self.cols = cols;
            self.rows = rows;
            // SAFETY: `self.term` is valid; default 8x16 cell pixel geometry.
            unsafe {
                let _ = (self.api.terminal_resize)(self.term, cols, rows, 8, 16);
            }
            self.shadow.resize(cols, rows);
        }

        fn size(&self) -> (u16, u16) {
            (self.cols, self.rows)
        }

        fn cursor(&self) -> VtCursor {
            let mut cur = self.shadow.cursor();
            if let Some(vis) = self.query_mode(MODE_CURSOR_VISIBLE) {
                cur.visible = vis;
            }
            cur
        }

        fn modes(&self) -> VtModes {
            let fallback = self.shadow.modes();
            let alt = combine_alt_screen_modes(
                self.query_mode(MODE_ALT_SCREEN_1049),
                self.query_mode(MODE_ALT_SCREEN_1047),
                self.query_mode(MODE_ALT_SCREEN_47),
                fallback.alternate_screen,
            );
            let app_cursor = self
                .query_mode(MODE_APP_CURSOR)
                .unwrap_or(fallback.application_cursor);
            let bp = self
                .query_mode(MODE_BRACKETED_PASTE)
                .unwrap_or(fallback.bracketed_paste);
            let mouse_any = match (
                self.query_mode(MODE_MOUSE_X10),
                self.query_mode(MODE_MOUSE_BUTTON),
                self.query_mode(MODE_MOUSE_ANY),
            ) {
                (None, None, None) => fallback.mouse_any,
                (a, b, c) => a.unwrap_or(false) || b.unwrap_or(false) || c.unwrap_or(false),
            };
            let mouse_all = self
                .query_mode(MODE_MOUSE_ANY)
                .unwrap_or(fallback.mouse_all);
            let mouse_sgr = self
                .query_mode(MODE_MOUSE_SGR)
                .unwrap_or(fallback.mouse_sgr);
            let sync_update = self
                .query_mode(MODE_SYNC_OUTPUT)
                .unwrap_or(fallback.synchronized_update);
            let cursor_visible = self
                .query_mode(MODE_CURSOR_VISIBLE)
                .unwrap_or(fallback.cursor_visible);

            VtModes {
                alternate_screen: alt,
                application_cursor: app_cursor,
                bracketed_paste: bp,
                mouse_any,
                mouse_all,
                mouse_sgr,
                synchronized_update: sync_update,
                cursor_visible,
            }
        }

        fn title(&self) -> String {
            self.shadow.title()
        }

        fn history_size(&mut self) -> usize {
            self.shadow.history_size()
        }

        fn render_ansi_rows(&mut self, max_lines: Option<usize>) -> (String, usize) {
            self.shadow.render_ansi_rows(max_lines)
        }

        fn render_plain(&mut self, max_lines: Option<usize>) -> String {
            if let Some(bytes) =
                format_terminal_raw(self.api, self.term, GHOSTTY_FORMATTER_FORMAT_PLAIN, true)
            {
                let text = String::from_utf8_lossy(&bytes).into_owned();
                return match max_lines {
                    Some(n) => {
                        let lines: Vec<&str> = text.lines().collect();
                        let min_h = usize::from(self.rows).min(lines.len());
                        let want = n.clamp(min_h, lines.len());
                        let start = lines.len().saturating_sub(want);
                        lines[start..].join("\n")
                    }
                    None => text,
                };
            }
            self.shadow.render_plain(max_lines)
        }

        fn rehydrate_vt(&mut self) -> Vec<u8> {
            if let Some(vt_bytes) =
                format_terminal_raw(self.api, self.term, GHOSTTY_FORMATTER_FORMAT_VT, false)
            {
                if !vt_bytes.is_empty() {
                    return vt_bytes;
                }
            }
            self.shadow.rehydrate_vt()
        }

        fn backend_name(&self) -> &'static str {
            "libghostty-vt"
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn probe_does_not_panic_when_library_missing() {
        // Whether libghostty-vt is installed or not, probing must never panic.
        let _ = probe_ghostty_vt_library();
    }

    #[test]
    fn candidate_paths_include_platform_filename() {
        let paths = candidate_library_paths();
        let expected = platform_library_filename();
        assert!(!paths.is_empty());
        assert!(
            paths
                .iter()
                .any(|p| p.file_name().and_then(|s| s.to_str()) == Some(expected)),
            "expected {expected} in {paths:?}"
        );
    }

    #[test]
    fn ghostty_dec_mode_packing_clears_ansi_bit() {
        assert_eq!(ghostty_mode_dec(2004), 2004);
        assert_eq!(ghostty_mode_dec(1049), 1049);
        assert_eq!(ghostty_mode_dec(0x8000 | 4), 4);
    }

    #[test]
    fn combine_alt_screen_modes_ors_1049_1047_and_47_without_short_circuiting() {
        // Regression test: `Some(false)` for 1049 must NOT mask `Some(true)` for 1047 or 47.
        assert!(combine_alt_screen_modes(
            Some(false),
            Some(true),
            Some(false),
            false
        ));
        assert!(combine_alt_screen_modes(
            Some(false),
            Some(false),
            Some(true),
            false
        ));
        assert!(combine_alt_screen_modes(
            Some(true),
            Some(false),
            Some(false),
            false
        ));
        assert!(!combine_alt_screen_modes(
            Some(false),
            Some(false),
            Some(false),
            true
        ));
        assert!(combine_alt_screen_modes(None, None, None, true));
        assert!(!combine_alt_screen_modes(None, None, None, false));
    }

    #[cfg(unix)]
    #[test]
    fn ffi_abi_types_match_c_pointer_and_option_layout() {
        assert_eq!(std::mem::size_of::<unix_ffi::GhosttyMode>(), 2);
        assert_eq!(
            std::mem::align_of::<unix_ffi::GhosttyTerminalOptions>(),
            std::mem::align_of::<usize>()
        );
        assert!(
            std::mem::size_of::<unix_ffi::GhosttyTerminalOptions>()
                >= std::mem::size_of::<usize>() + 4
        );
        assert_eq!(
            std::mem::size_of::<unix_ffi::FnTerminalNewV1>(),
            std::mem::size_of::<*mut std::ffi::c_void>()
        );
        assert_eq!(
            std::mem::size_of::<unix_ffi::FnTerminalNewLegacy>(),
            std::mem::size_of::<*mut std::ffi::c_void>()
        );
    }

    #[test]
    fn select_terminal_new_abi_detects_v1_vs_legacy_from_major_version() {
        assert!(!select_terminal_new_abi_is_v1(None));
        assert!(!select_terminal_new_abi_is_v1(Some(0)));
        assert!(select_terminal_new_abi_is_v1(Some(1)));
        assert!(select_terminal_new_abi_is_v1(Some(2)));
    }

    #[test]
    fn reply_dedup_preserves_osc7501_and_distinct_decrqm_and_xtgettcap() {
        let existing = vec![
            b"\x1b[?62;22c".to_vec(),
            b"\x1b[?2026;1$y".to_vec(),
            b"\x1bP1+r544e=787465726d\x1b\\".to_vec(),
        ];
        // Duplicate DA1 / same DECRQM mode / same XTGETTCAP cap are skipped.
        assert!(reply_kind_already_present(&existing, b"\x1b[?62;22c"));
        assert!(reply_kind_already_present(&existing, b"\x1b[?2026;2$y"));
        assert!(reply_kind_already_present(
            &existing,
            b"\x1bP1+r544e=67686f73747479\x1b\\"
        ));
        // Distinct DECRQM mode, distinct XTGETTCAP cap, OSC 7501, and theme OSC 11 are preserved.
        assert!(!reply_kind_already_present(&existing, b"\x1b[?2004;2$y"));
        assert!(!reply_kind_already_present(
            &existing,
            b"\x1bP1+r524742=382f382f38\x1b\\"
        ));
        assert!(!reply_kind_already_present(
            &existing,
            crate::mux::vt_backend::OSC_7501_CAPABILITY_REPLY
        ));
        assert!(!reply_kind_already_present(
            &existing,
            b"\x1b]11;rgb:1f1f/1f1f/2828\x1b\\"
        ));
    }
}
