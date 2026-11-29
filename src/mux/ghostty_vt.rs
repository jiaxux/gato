//! Runtime dynamic FFI bindings for `libghostty-vt` (Ghostty's standalone C ABI
//! virtual terminal engine).
//!
//! Uses `libc::dlopen` / `libc::dlsym` on Unix so `gato` compiles 100% offline
//! with zero C headers or link-time shared library requirements, and seamlessly
//! activates `libghostty-vt` at runtime whenever `libghostty-vt.{dylib,so}` is
//! present on the host. If the library is absent or its ABI check fails,
//! callers transparently fall back to [`crate::mux::vt_backend::Vt100Backend`].

use std::path::PathBuf;

use crate::mux::vt_backend::{
    Osc52Scanner, SyncUpdateScanner, VtBackend, VtCursor, VtEffects, VtModes,
};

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

#[cfg(unix)]
mod unix_ffi {
    use super::*;
    use std::ffi::{c_char, c_int, c_void, CString};
    use std::sync::{Mutex, OnceLock};

    // --- libghostty-vt 1.0+ C ABI definitions (<ghostty/vt/*.h>) ---

    type GhosttyResult = c_int;
    type GhosttyTerminal = *mut c_void;
    type GhosttyFormatter = *mut c_void;
    type GhosttyAllocator = c_void;
    type GhosttyMode = u16;

    const GHOSTTY_SUCCESS: GhosttyResult = 0;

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
    const MODE_ALT_SCREEN_47: GhosttyMode = ghostty_mode_dec(47);
    const MODE_BRACKETED_PASTE: GhosttyMode = ghostty_mode_dec(2004);
    const MODE_SYNC_OUTPUT: GhosttyMode = ghostty_mode_dec(2026);

    /// Equivalent to C `GhosttyTerminalOptions` (`ghostty/vt/terminal.h`).
    #[repr(C)]
    #[derive(Clone, Copy)]
    struct GhosttyTerminalOptions {
        cols: u16,
        rows: u16,
        max_scrollback: usize,
    }

    /// Equivalent to C `GHOSTTY_INIT_SIZED(T)` helper for sized C ABI structs.
    #[allow(dead_code)]
    #[repr(C)]
    #[derive(Clone, Copy)]
    struct GhosttySizedHeader {
        size: usize,
    }

    type WritePtyCb = unsafe extern "C" fn(
        terminal: GhosttyTerminal,
        userdata: *mut c_void,
        data: *const u8,
        len: usize,
    );

    type FnTerminalNew = unsafe extern "C" fn(
        alloc: *const GhosttyAllocator,
        out: *mut GhosttyTerminal,
        opts: GhosttyTerminalOptions,
    ) -> GhosttyResult;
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
    type FnTerminalModeGet = unsafe extern "C" fn(
        term: GhosttyTerminal,
        mode: GhosttyMode,
        out: *mut bool,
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
        terminal_new: FnTerminalNew,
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

    // SAFETY: Function pointers loaded from a permanently-resident dlopen
    // handle are immutable and thread-safe to share across threads.
    unsafe impl Send for GhosttyVtApi {}
    unsafe impl Sync for GhosttyVtApi {}

    static LOADED_API: OnceLock<Option<GhosttyVtApi>> = OnceLock::new();

    pub(super) fn loaded_api() -> Option<&'static GhosttyVtApi> {
        LOADED_API.get_or_init(try_load_api).as_ref()
    }

    unsafe fn load_sym<T>(handle: *mut c_void, name: &[u8]) -> Option<T> {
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
            let resolved = unsafe {
                let terminal_new: Option<FnTerminalNew> = load_sym(handle, b"ghostty_terminal_new");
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
                if abi_smoke_check(&api) {
                    tracing::info!(path = %api.library_path, "loaded libghostty-vt dynamically");
                    return Some(api);
                }
                tracing::warn!(
                    path = %api.library_path,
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

    /// Create and immediately inspect a tiny terminal instance to verify that
    /// the loaded `.dylib`/`.so` matches our `GhosttyTerminalOptions` /
    /// `GhosttyTerminalData` ABI before trusting it for live panes.
    fn abi_smoke_check(api: &GhosttyVtApi) -> bool {
        let opts = GhosttyTerminalOptions {
            cols: 20,
            rows: 5,
            max_scrollback: 4096,
        };
        let mut term: GhosttyTerminal = std::ptr::null_mut();
        // SAFETY: Valid pointers and initialized options struct.
        let rc = unsafe { (api.terminal_new)(std::ptr::null(), &mut term, opts) };
        if rc != GHOSTTY_SUCCESS || term.is_null() {
            return false;
        }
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
        unsafe {
            (api.terminal_free)(term);
        }
        rc_c == GHOSTTY_SUCCESS && rc_r == GHOSTTY_SUCCESS && cols == 20 && rows == 5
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
        let sink = &mut *(userdata.cast::<WritePtySink>());
        let slice = std::slice::from_raw_parts(data, len);
        sink.pending.push(slice.to_vec());
    }

    struct GhosttyInner {
        api: &'static GhosttyVtApi,
        term: GhosttyTerminal,
        /// Heap-pinned sink for `GHOSTTY_TERMINAL_OPT_WRITE_PTY` callbacks.
        write_sink: Box<WritePtySink>,
        cols: u16,
        rows: u16,
        /// Lightweight shadow parser used for cursor/title/history/ANSI-row
        /// extraction when a loaded `libghostty-vt` build does not expose
        /// every optional inspection key, while `GhosttyTerminal` remains the
        /// authoritative engine for VT parsing, reflow, mode queries, and
        /// `FORMAT_VT` / `FORMAT_PLAIN` snapshots.
        shadow: crate::mux::vt_backend::Vt100Backend,
        osc52: Osc52Scanner,
        sync_update: SyncUpdateScanner,
    }

    // SAFETY: All access to raw `GhosttyTerminal` pointers is serialized by the
    // surrounding `Mutex<GhosttyInner>`.
    unsafe impl Send for GhosttyInner {}

    impl Drop for GhosttyInner {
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

    impl GhosttyInner {
        fn query_mode(&self, mode: GhosttyMode) -> Option<bool> {
            let f = self.api.terminal_mode_get?;
            let mut enabled = false;
            // SAFETY: Valid `self.term` and output `bool` pointer.
            let rc = unsafe { f(self.term, mode, &mut enabled) };
            if rc == GHOSTTY_SUCCESS {
                Some(enabled)
            } else {
                None
            }
        }

        fn format_terminal(&self, format: c_int, trim: bool) -> Option<Vec<u8>> {
            let mut fmt: GhosttyFormatter = std::ptr::null_mut();
            // SAFETY: Valid terminal handle; formatter is freed before returning.
            let rc =
                unsafe { (self.api.formatter_terminal_new)(std::ptr::null(), &mut fmt, self.term) };
            if rc != GHOSTTY_SUCCESS || fmt.is_null() {
                return None;
            }

            let res = unsafe {
                let _ = (self.api.formatter_set)(
                    fmt,
                    GHOSTTY_FORMATTER_OPT_EMIT,
                    (&format as *const c_int).cast::<c_void>(),
                );
                let _ = (self.api.formatter_set)(
                    fmt,
                    GHOSTTY_FORMATTER_OPT_TRIM,
                    (&trim as *const bool).cast::<c_void>(),
                );
                let mut ptr: *mut u8 = std::ptr::null_mut();
                let mut len: usize = 0;
                let frc =
                    (self.api.formatter_format_alloc)(fmt, std::ptr::null(), &mut ptr, &mut len);
                let bytes = if frc == GHOSTTY_SUCCESS && !ptr.is_null() {
                    let slice = std::slice::from_raw_parts(ptr, len);
                    let owned = slice.to_vec();
                    (self.api.ghostty_free)(std::ptr::null(), ptr, len);
                    Some(owned)
                } else {
                    None
                };
                (self.api.formatter_free)(fmt);
                bytes
            };
            res
        }
    }

    /// Virtual terminal backend powered by `libghostty-vt` via runtime `dlopen`.
    pub struct GhosttyVtBackend {
        inner: Mutex<GhosttyInner>,
    }

    impl GhosttyVtBackend {
        pub(super) fn try_new(cols: u16, rows: u16, scrollback_lines: usize) -> Option<Self> {
            let api = loaded_api()?;
            let cols = cols.max(1);
            let rows = rows.max(1);
            // `GhosttyTerminalOptions.max_scrollback` is a byte budget.
            let scrollback_bytes = scrollback_lines
                .saturating_mul(usize::from(cols.max(80)))
                .saturating_mul(16)
                .clamp(64 * 1024, 64 * 1024 * 1024);

            let opts = GhosttyTerminalOptions {
                cols,
                rows,
                max_scrollback: scrollback_bytes,
            };
            let mut term: GhosttyTerminal = std::ptr::null_mut();
            // SAFETY: Valid pointers and options struct.
            let rc = unsafe { (api.terminal_new)(std::ptr::null(), &mut term, opts) };
            if rc != GHOSTTY_SUCCESS || term.is_null() {
                return None;
            }

            let mut write_sink = Box::new(WritePtySink {
                pending: Vec::new(),
            });

            if let Some(set_fn) = api.terminal_set {
                let ud_ptr = (&mut *write_sink as *mut WritePtySink).cast::<c_void>();
                let cb: WritePtyCb = write_pty_trampoline;
                // SAFETY: `write_sink` stays heap-pinned for the lifetime of `GhosttyInner`,
                // and `GhosttyInner::drop` frees `term` before `write_sink` is dropped.
                unsafe {
                    let _ = set_fn(term, GHOSTTY_TERMINAL_OPT_USERDATA, ud_ptr);
                    let _ = set_fn(
                        term,
                        GHOSTTY_TERMINAL_OPT_WRITE_PTY,
                        (cb as *const ()).cast::<c_void>(),
                    );
                }
            }

            let shadow = crate::mux::vt_backend::Vt100Backend::new(cols, rows, scrollback_lines);

            Some(Self {
                inner: Mutex::new(GhosttyInner {
                    api,
                    term,
                    write_sink,
                    cols,
                    rows,
                    shadow,
                    osc52: Osc52Scanner::new(),
                    sync_update: SyncUpdateScanner::default(),
                }),
            })
        }
    }

    impl VtBackend for GhosttyVtBackend {
        fn process(&mut self, bytes: &[u8]) -> VtEffects {
            if bytes.is_empty() {
                return VtEffects::default();
            }
            let mut inner = self.inner.lock().unwrap_or_else(|e| e.into_inner());
            let clipboard = inner.osc52.feed(bytes);
            inner.sync_update.feed(bytes);

            // Feed libghostty-vt first so it processes VT queries & updates grid/reflow.
            // SAFETY: `inner.term` is valid and serialized by `Mutex`.
            unsafe {
                (inner.api.terminal_vt_write)(inner.term, bytes.as_ptr(), bytes.len());
            }
            let ghostty_writes = std::mem::take(&mut inner.write_sink.pending);

            let mut effects = inner.shadow.process(bytes);
            // Prefer libghostty-vt's own `WRITE_PTY` responses when it emitted any
            // (avoid sending duplicate DSR/DA replies to the PTY).
            if !ghostty_writes.is_empty() {
                effects.write_pty = ghostty_writes;
            }
            if clipboard.is_some() {
                effects.clipboard = clipboard;
            }
            effects
        }

        fn resize(&mut self, cols: u16, rows: u16) {
            let cols = cols.max(1);
            let rows = rows.max(1);
            let mut inner = self.inner.lock().unwrap_or_else(|e| e.into_inner());
            if cols == inner.cols && rows == inner.rows {
                return;
            }
            inner.cols = cols;
            inner.rows = rows;
            // SAFETY: `inner.term` is valid; default 8x16 cell pixel geometry.
            unsafe {
                let _ = (inner.api.terminal_resize)(inner.term, cols, rows, 8, 16);
            }
            inner.shadow.resize(cols, rows);
        }

        fn size(&self) -> (u16, u16) {
            let inner = self.inner.lock().unwrap_or_else(|e| e.into_inner());
            (inner.cols, inner.rows)
        }

        fn cursor(&self) -> VtCursor {
            let inner = self.inner.lock().unwrap_or_else(|e| e.into_inner());
            let mut cur = inner.shadow.cursor();
            if let Some(vis) = inner.query_mode(MODE_CURSOR_VISIBLE) {
                cur.visible = vis;
            }
            cur
        }

        fn modes(&self) -> VtModes {
            let inner = self.inner.lock().unwrap_or_else(|e| e.into_inner());
            let fallback = inner.shadow.modes();
            let alt = inner
                .query_mode(MODE_ALT_SCREEN_1049)
                .or_else(|| inner.query_mode(MODE_ALT_SCREEN_47))
                .unwrap_or(fallback.alternate_screen);
            let app_cursor = inner
                .query_mode(MODE_APP_CURSOR)
                .unwrap_or(fallback.application_cursor);
            let bp = inner
                .query_mode(MODE_BRACKETED_PASTE)
                .unwrap_or(fallback.bracketed_paste);
            let mouse_any = match (
                inner.query_mode(MODE_MOUSE_X10),
                inner.query_mode(MODE_MOUSE_BUTTON),
                inner.query_mode(MODE_MOUSE_ANY),
            ) {
                (Some(a), Some(b), Some(c)) => a || b || c,
                _ => fallback.mouse_any,
            };
            let mouse_sgr = inner
                .query_mode(MODE_MOUSE_SGR)
                .unwrap_or(fallback.mouse_sgr);
            let sync_update = inner
                .query_mode(MODE_SYNC_OUTPUT)
                .unwrap_or_else(|| inner.sync_update.is_active() || fallback.synchronized_update);
            let cursor_visible = inner
                .query_mode(MODE_CURSOR_VISIBLE)
                .unwrap_or(fallback.cursor_visible);

            VtModes {
                alternate_screen: alt,
                application_cursor: app_cursor,
                bracketed_paste: bp,
                mouse_any,
                mouse_sgr,
                synchronized_update: sync_update,
                cursor_visible,
            }
        }

        fn title(&self) -> String {
            let inner = self.inner.lock().unwrap_or_else(|e| e.into_inner());
            inner.shadow.title()
        }

        fn history_size(&self) -> usize {
            let inner = self.inner.lock().unwrap_or_else(|e| e.into_inner());
            inner.shadow.history_size()
        }

        fn render_ansi_rows(&self, max_lines: Option<usize>) -> (String, usize) {
            let inner = self.inner.lock().unwrap_or_else(|e| e.into_inner());
            inner.shadow.render_ansi_rows(max_lines)
        }

        fn render_plain(&self, max_lines: Option<usize>) -> String {
            let inner = self.inner.lock().unwrap_or_else(|e| e.into_inner());
            if let Some(bytes) = inner.format_terminal(GHOSTTY_FORMATTER_FORMAT_PLAIN, true) {
                let text = String::from_utf8_lossy(&bytes).into_owned();
                return match max_lines {
                    Some(n) => {
                        let lines: Vec<&str> = text.lines().collect();
                        let min_h = usize::from(inner.rows).min(lines.len());
                        let want = n.clamp(min_h, lines.len());
                        let start = lines.len().saturating_sub(want);
                        lines[start..].join("\n")
                    }
                    None => text,
                };
            }
            inner.shadow.render_plain(max_lines)
        }

        fn rehydrate_vt(&self) -> Vec<u8> {
            let inner = self.inner.lock().unwrap_or_else(|e| e.into_inner());
            if let Some(vt_bytes) = inner.format_terminal(GHOSTTY_FORMATTER_FORMAT_VT, false) {
                if !vt_bytes.is_empty() {
                    return vt_bytes;
                }
            }
            inner.shadow.rehydrate_vt()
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
}
