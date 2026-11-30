//! Full-pane inline media previewer (images, PDFs, and videos) powered by the
//! Kitty Graphics Protocol.
//!
//! Designed for both local macOS sessions and remote Linux workstations over
//! SSH in Ghostty/Kitty/WezTerm: discovers media files in the active session's
//! workspace, pins any paths recently mentioned in the agent's pane output at
//! the top, and renders PNG frames on a background thread with an in-memory
//! LRU cache so scrolling, PDF page turning, and video scrubbing stay smooth
//! without leaving `gato` or copying files locally.

use std::collections::{HashMap, HashSet, VecDeque};
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{mpsc, Arc, Condvar, Mutex};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

const SLIDE_OPEN_DURATION: Duration = Duration::from_millis(170);
const SLIDE_CLOSE_DURATION: Duration = Duration::from_millis(95);
/// Grace window past `SLIDE_OPEN_DURATION` during which `is_animating()` stays
/// true waiting for `render_docked()` to paint the final settled frame and
/// place the Kitty graphic. Bounding this grace window prevents an occluded
/// docked panel (e.g. while `diff_view` or `settings` is open) from spinning
/// the event loop at 60fps indefinitely.
const SLIDE_OPEN_SETTLE_GRACE: Duration = Duration::from_millis(120);
/// Hard upper bound for any single background media render subprocess
/// (`ffmpeg`, `pdftoppm`, `magick`, `sips`, `ffprobe`, `pdfinfo`) so a
/// corrupted file can never wedge the single background render worker.
const SUBPROCESS_TIMEOUT: Duration = Duration::from_secs(30);
/// Docked slide progress threshold at which the Kitty graphic is placed.
/// Waiting until the split has nearly settled avoids repeated Kitty uploads/
/// placements across intermediate narrow slide frames while keeping the final
/// image crisp as soon as the split lands.
const DOCKED_GRAPHIC_PROGRESS_THRESHOLD: f32 = 0.98;

/// Smooth cubic ease-out curve on `0.0..=1.0` (`1 - (1 - t)^3`).
/// Gives distinct column motion on every 16ms frame while settling smoothly.
fn ease_out_cubic(t: f32) -> f32 {
    let inv = 1.0 - t.clamp(0.0, 1.0);
    1.0 - inv * inv * inv
}

/// RAII cleanup guard for temporary files created during PDF/image conversion
/// so a failed conversion or panic never leaks files in `$TMPDIR`.
struct TempFileGuard(PathBuf);

impl Drop for TempFileGuard {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.0);
    }
}

use base64::Engine;
use crossterm::event::{KeyCode, KeyEvent, KeyModifiers, MouseEvent, MouseEventKind};
use ratatui::prelude::*;
use ratatui::widgets::*;
use tokio::sync::Notify;

use super::agent_icons::{terminal_cell_pixel_aspect, MediaGraphic};
use super::styles::Theme;

const MAX_WALK_DEPTH: usize = 6;
const MAX_MEDIA_FILES: usize = 500;
const MAX_WALK_ENTRIES: usize = 10_000;
const MAX_CACHE_ENTRIES: usize = 12;
const MAX_CACHE_TOTAL_BYTES: usize = 32 * 1024 * 1024;
const MAX_CAPTURE_STDOUT_BYTES: usize = 32 * 1024 * 1024;
const MAX_CAPTURE_STDERR_BYTES: usize = 64 * 1024;
const DIRECT_PNG_MAX_BYTES: usize = 1_500_000;
const MAX_FALLBACK_PNG_BYTES: u64 = 8 * 1024 * 1024;
const DIRECT_PNG_MAX_WIDTH: u32 = 1600;
const DIRECT_PNG_MAX_HEIGHT: u32 = 1200;

const SKIP_DIRS: &[&str] = &[
    ".git",
    "node_modules",
    "target",
    ".venv",
    "venv",
    "__pycache__",
    ".cache",
    ".next",
    "dist",
    "build",
    ".tox",
    ".mypy_cache",
    ".pytest_cache",
    ".cargo",
];

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum MediaKind {
    Image,
    Pdf,
    Video,
}

impl MediaKind {
    /// Zero-allocation case-insensitive extension classifier shared by both
    /// path resolution and the hot-path `line_might_contain_media` scanner.
    pub(crate) fn from_ext(ext: &str) -> Option<Self> {
        let bytes = ext.as_bytes();
        if !(3..=4).contains(&bytes.len()) {
            return None;
        }
        let mut lower = [0u8; 4];
        for (dst, &b) in lower.iter_mut().zip(bytes) {
            *dst = b.to_ascii_lowercase();
        }
        match &lower[..bytes.len()] {
            b"png" | b"jpg" | b"jpeg" | b"webp" | b"gif" | b"svg" | b"bmp" | b"tif" | b"tiff" => {
                Some(Self::Image)
            }
            b"pdf" => Some(Self::Pdf),
            b"mp4" | b"mov" | b"mkv" | b"webm" | b"avi" | b"m4v" => Some(Self::Video),
            _ => None,
        }
    }

    pub(crate) fn from_path(path: &Path) -> Option<Self> {
        Self::from_ext(path.extension()?.to_str()?)
    }

    fn tag(self) -> &'static str {
        match self {
            Self::Image => "IMG",
            Self::Pdf => "PDF",
            Self::Video => "VID",
        }
    }
}

#[derive(Debug, Clone)]
pub(crate) struct MediaEntry {
    pub path: PathBuf,
    /// Pre-canonicalized path cached at discovery time so `focus_path` never
    /// runs O(N) `std::fs::canonicalize()` syscalls on the UI thread.
    pub canonical_path: PathBuf,
    pub display_path: String,
    pub kind: MediaKind,
    pub size_bytes: u64,
    pub modified_secs: u64,
    pub from_chat: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum MediaPreviewAction {
    Continue,
    Close,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum MediaPreviewLayout {
    /// Docked side-by-side beside the live chat preview so the user can keep
    /// reading and typing in live-send while inspecting media.
    Docked,
    /// Full-screen overlay with left file list and full-pane media canvas.
    Full,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum MediaPreviewMouseResult {
    /// Mouse event fell outside the docked media panel; pass to normal routing.
    Ignored,
    /// Event was handled by the media previewer.
    Consumed,
    /// User clicked the close button.
    Close,
}

#[derive(Default, Clone, Copy)]
struct ToolbarButtons {
    prev: Rect,
    next: Rect,
    sheet: Rect,
    toggle_layout: Rect,
    close: Rect,
}

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
enum RenderKey {
    Image(PathBuf),
    Pdf { path: PathBuf, page: u32 },
    VideoFrame { path: PathBuf, secs_tenths: u32 },
    VideoSheet(PathBuf),
}

#[derive(Clone)]
struct RenderedFrame {
    graphic_key: u64,
    png_b64: Arc<str>,
    width: u32,
    height: u32,
    pdf_pages: Option<u32>,
    video_duration_secs: Option<f64>,
}

struct RenderResult {
    generation: u64,
    key: RenderKey,
    outcome: Result<RenderedFrame, String>,
}

#[derive(Default, Clone, Copy)]
struct FileMeta {
    pdf_pages: Option<u32>,
    video_duration_secs: Option<f64>,
}

struct PendingRenderJob {
    generation: u64,
    key: RenderKey,
    known_meta: FileMeta,
}

struct RenderWorkerShared {
    pending: Mutex<Option<PendingRenderJob>>,
    condvar: Condvar,
    closed: Arc<AtomicBool>,
}

/// Single bounded background render worker with latest-job conflation.
///
/// Rapid scrubbing/clicking overwrites the single pending slot instead of
/// spawning unbounded parallel threads and `ffmpeg`/`pdftoppm` subprocesses.
/// The worker thread starts lazily on the first render request and exits
/// cleanly (killing any active stale subprocess) when `MediaPreviewView` drops.
struct RenderWorker {
    shared: Arc<RenderWorkerShared>,
    started: bool,
    generation: Arc<AtomicU64>,
    result_tx: mpsc::Sender<RenderResult>,
    wake: Arc<Notify>,
}

impl RenderWorker {
    fn new(
        generation: Arc<AtomicU64>,
        result_tx: mpsc::Sender<RenderResult>,
        wake: Arc<Notify>,
    ) -> Self {
        Self {
            shared: Arc::new(RenderWorkerShared {
                pending: Mutex::new(None),
                condvar: Condvar::new(),
                closed: Arc::new(AtomicBool::new(false)),
            }),
            started: false,
            generation,
            result_tx,
            wake,
        }
    }

    fn submit(&mut self, job: PendingRenderJob) {
        {
            let mut slot = self
                .shared
                .pending
                .lock()
                .unwrap_or_else(|e| e.into_inner());
            *slot = Some(job);
        }
        self.shared.condvar.notify_one();

        if !self.started {
            self.started = true;
            let shared = Arc::clone(&self.shared);
            let generation = Arc::clone(&self.generation);
            let tx = self.result_tx.clone();
            let wake = Arc::clone(&self.wake);
            let _ = std::thread::Builder::new()
                .name("gato-media-render".to_string())
                .spawn(move || run_render_worker_loop(shared, generation, tx, wake));
        }
    }

    fn cancel_pending(&self) {
        let mut slot = self
            .shared
            .pending
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        *slot = None;
    }

    fn shutdown(&self) {
        self.shared.closed.store(true, Ordering::Release);
        {
            let mut slot = self
                .shared
                .pending
                .lock()
                .unwrap_or_else(|e| e.into_inner());
            *slot = None;
        }
        self.shared.condvar.notify_one();
    }
}

#[derive(Clone)]
struct CancelToken {
    generation: Arc<AtomicU64>,
    expected_gen: u64,
    closed: Arc<AtomicBool>,
}

impl CancelToken {
    #[inline]
    fn is_cancelled(&self) -> bool {
        self.closed.load(Ordering::Acquire)
            || self.generation.load(Ordering::Acquire) != self.expected_gen
    }
}

enum RenderJobOutcome {
    Done(Result<RenderedFrame, String>),
    Cancelled,
}

enum CommandAbort {
    Cancelled,
    TimedOut,
    SpawnFailed,
}

fn run_render_worker_loop(
    shared: Arc<RenderWorkerShared>,
    generation: Arc<AtomicU64>,
    tx: mpsc::Sender<RenderResult>,
    wake: Arc<Notify>,
) {
    loop {
        let job = {
            let mut slot = shared.pending.lock().unwrap_or_else(|e| e.into_inner());
            loop {
                if shared.closed.load(Ordering::Acquire) {
                    return;
                }
                if let Some(job) = slot.take() {
                    break job;
                }
                slot = shared.condvar.wait(slot).unwrap_or_else(|e| e.into_inner());
            }
        };

        let cancel = CancelToken {
            generation: Arc::clone(&generation),
            expected_gen: job.generation,
            closed: Arc::clone(&shared.closed),
        };
        if cancel.is_cancelled() {
            continue;
        }

        match render_key_to_frame(&job.key, job.known_meta, &cancel) {
            RenderJobOutcome::Cancelled => continue,
            RenderJobOutcome::Done(outcome) => {
                if cancel.is_cancelled() {
                    continue;
                }
                if tx
                    .send(RenderResult {
                        generation: job.generation,
                        key: job.key,
                        outcome,
                    })
                    .is_err()
                {
                    return;
                }
                wake.notify_one();
            }
        }
    }
}

pub(crate) struct MediaPreviewView {
    session_id: String,
    workspace_root: PathBuf,
    session_title: String,
    chat_snapshot: String,
    layout: MediaPreviewLayout,
    kitty_enabled: bool,
    entries: Vec<MediaEntry>,
    filtered_indices: Vec<usize>,
    selected: usize,
    filter_active: bool,
    filter_query: String,
    /// Current 1-based page for PDF viewing.
    pdf_page: u32,
    /// Current scrub position (seconds) for video viewing.
    video_pos_secs: f64,
    /// When true, renders a 3x3 contact sheet for videos instead of a single frame.
    video_contact_sheet: bool,
    /// Cached per-file metadata (PDF page count, video duration).
    meta_by_path: HashMap<PathBuf, FileMeta>,
    /// Small FIFO/LRU cache of rendered PNG frames.
    cache: HashMap<RenderKey, RenderedFrame>,
    cache_order: VecDeque<RenderKey>,
    cache_bytes: usize,
    /// Active key currently being rendered in the background (if any).
    loading_key: Option<RenderKey>,
    /// Last render error for the currently selected item.
    last_error: Option<String>,
    /// Monotonic generation to discard stale worker responses.
    generation: Arc<AtomicU64>,
    next_graphic_key: u64,
    #[cfg_attr(not(test), allow(dead_code))]
    result_tx: mpsc::Sender<RenderResult>,
    result_rx: mpsc::Receiver<RenderResult>,
    worker: RenderWorker,
    wake: Arc<Notify>,
    /// Background directory discovery scan state so opening/refreshing the
    /// previewer never blocks the UI thread on up to 10k `readdir`/`stat` calls.
    scan_generation: u64,
    scan_rx: Option<mpsc::Receiver<(u64, Vec<MediaEntry>)>>,
    scan_preferred_path: Option<PathBuf>,
    /// Cached `terminal_cell_pixel_aspect()` keyed by terminal `(cols, rows)`
    /// so steady frames avoid per-frame `ioctl(TIOCGWINSZ)`.
    cached_cell_aspect: Option<(u16, u16, f64, f64)>,
    /// Latest graphic placement computed during `render()` for `KittyIconRenderer`.
    current_graphic: Option<MediaGraphic>,
    /// Hit-test areas captured during `render()` for mouse interaction.
    outer_area: Rect,
    list_area: Rect,
    preview_area: Rect,
    buttons: ToolbarButtons,
    list_scroll_offset: usize,
    /// Smooth slide-in / slide-out animation clock for the docked split panel.
    slide_started: Instant,
    slide_closing: bool,
    /// Starting progress (`0.0..=1.0`) for the current slide segment so
    /// mid-animation reversals (`begin_close` / `cancel_close`) never jump.
    slide_from: f32,
    /// Whether the final settled frame (`progress >= 1.0`) of the current
    /// docked slide-open has been painted. Keeps `is_animating()` true past
    /// `SLIDE_OPEN_DURATION` until `render_docked()` renders the settled frame
    /// and places the Kitty graphic.
    slide_open_settled: bool,
}

impl Drop for MediaPreviewView {
    fn drop(&mut self) {
        self.generation.fetch_add(1, Ordering::Release);
        self.worker.shutdown();
    }
}

impl MediaPreviewView {
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn new(
        session_id: String,
        workspace_root: PathBuf,
        session_title: String,
        chat_snapshot: String,
        initial_path: Option<PathBuf>,
        layout: MediaPreviewLayout,
        kitty_enabled: bool,
        wake: Arc<Notify>,
    ) -> Self {
        let (result_tx, result_rx) = mpsc::channel();
        let generation = Arc::new(AtomicU64::new(1));
        let worker = RenderWorker::new(
            Arc::clone(&generation),
            result_tx.clone(),
            Arc::clone(&wake),
        );
        let mut view = Self {
            session_id,
            workspace_root,
            session_title,
            chat_snapshot,
            layout,
            kitty_enabled,
            entries: Vec::new(),
            filtered_indices: Vec::new(),
            selected: 0,
            filter_active: false,
            filter_query: String::new(),
            pdf_page: 1,
            video_pos_secs: 0.0,
            video_contact_sheet: false,
            meta_by_path: HashMap::new(),
            cache: HashMap::new(),
            cache_order: VecDeque::new(),
            cache_bytes: 0,
            loading_key: None,
            last_error: None,
            generation,
            next_graphic_key: 1,
            result_tx,
            result_rx,
            worker,
            wake,
            scan_generation: 0,
            scan_rx: None,
            scan_preferred_path: None,
            cached_cell_aspect: None,
            current_graphic: None,
            outer_area: Rect::default(),
            list_area: Rect::default(),
            preview_area: Rect::default(),
            buttons: ToolbarButtons::default(),
            list_scroll_offset: 0,
            slide_started: Instant::now(),
            slide_closing: false,
            slide_from: 0.0,
            slide_open_settled: layout != MediaPreviewLayout::Docked,
        };
        if let Some(ref path) = initial_path {
            view.focus_path(path);
        }
        view.start_discovery_scan(initial_path);
        view
    }

    fn start_discovery_scan(&mut self, preferred_path: Option<PathBuf>) {
        self.scan_generation = self.scan_generation.wrapping_add(1);
        let gen = self.scan_generation;
        self.scan_preferred_path = preferred_path;
        let root = self.workspace_root.clone();
        let chat = self.chat_snapshot.clone();
        let wake = Arc::clone(&self.wake);
        let (tx, rx) = mpsc::channel();
        self.scan_rx = Some(rx);
        let _ = std::thread::Builder::new()
            .name("gato-media-scan".to_string())
            .spawn(move || {
                let entries = discover_media_files(&root, &chat);
                let _ = tx.send((gen, entries));
                wake.notify_one();
            });
    }

    fn apply_discovered_entries(
        &mut self,
        mut discovered: Vec<MediaEntry>,
        preferred_path: Option<PathBuf>,
    ) {
        // Preserve a pinned external entry (e.g. from `focus_path`) if it wasn't
        // inside the workspace walk.
        if let Some(ref pref) = preferred_path {
            let already_present = discovered.iter().any(|e| e.path == *pref);
            if !already_present {
                if let Some(existing) = self.entries.iter().find(|e| e.path == *pref).cloned() {
                    discovered.insert(0, existing);
                }
            }
        }
        self.entries = discovered;
        // Clear stale indices before rebuilding so nothing ever indexes `entries`
        // with pre-refresh indices.
        self.filtered_indices.clear();
        self.apply_filter_with_preferred(preferred_path.as_deref());
    }

    pub(crate) fn session_id(&self) -> &str {
        &self.session_id
    }

    pub(crate) fn is_docked(&self) -> bool {
        self.layout == MediaPreviewLayout::Docked
    }

    pub(crate) fn is_full(&self) -> bool {
        self.layout == MediaPreviewLayout::Full
    }

    pub(crate) fn set_layout(&mut self, layout: MediaPreviewLayout) {
        if self.layout != layout {
            if layout == MediaPreviewLayout::Docked {
                self.slide_started = Instant::now();
                self.slide_closing = false;
                self.slide_from = 0.0;
                self.slide_open_settled = false;
            } else {
                self.slide_open_settled = true;
            }
        }
        self.layout = layout;
    }

    pub(crate) fn toggle_layout(&mut self) {
        let next = match self.layout {
            MediaPreviewLayout::Docked => MediaPreviewLayout::Full,
            MediaPreviewLayout::Full => MediaPreviewLayout::Docked,
        };
        self.set_layout(next);
    }

    /// Begin a smooth slide-out animation for a docked panel. Returns `true`
    /// when the panel should be dropped immediately (e.g. Full mode or already
    /// finished closing). Clears `current_graphic` immediately so Kitty
    /// graphics disappear on frame 0 and never ghost over the chat while the
    /// split recedes.
    pub(crate) fn begin_close(&mut self) -> bool {
        self.current_graphic = None;
        if !self.is_docked() || self.is_close_finished() {
            return true;
        }
        if !self.slide_closing {
            self.slide_from = self.docked_slide_progress();
            self.slide_closing = true;
            self.slide_started = Instant::now();
        }
        false
    }

    /// Cancel an in-progress slide-out (e.g. user clicked another media link
    /// before the previous panel finished closing).
    pub(crate) fn cancel_close(&mut self) {
        if self.slide_closing {
            self.slide_from = self.docked_slide_progress();
            self.slide_closing = false;
            self.slide_started = Instant::now();
            self.slide_open_settled = false;
        }
    }

    /// Cubic ease-out progress in `0.0..=1.0` representing how open the docked
    /// split currently is.
    pub(crate) fn docked_slide_progress(&self) -> f32 {
        self.docked_slide_progress_at(self.slide_started.elapsed())
    }

    fn docked_slide_progress_at(&self, elapsed: Duration) -> f32 {
        if !self.is_docked() {
            return 1.0;
        }
        let duration = if self.slide_closing {
            SLIDE_CLOSE_DURATION
        } else {
            SLIDE_OPEN_DURATION
        };
        let raw = (elapsed.as_secs_f32() / duration.as_secs_f32()).clamp(0.0, 1.0);
        let eased = ease_out_cubic(raw);
        if self.slide_closing {
            (self.slide_from * (1.0 - eased)).clamp(0.0, 1.0)
        } else {
            (self.slide_from + (1.0 - self.slide_from) * eased).clamp(0.0, 1.0)
        }
    }

    pub(crate) fn is_animating(&self) -> bool {
        if !self.is_docked() {
            return false;
        }
        let elapsed = self.slide_started.elapsed();
        if self.slide_closing {
            elapsed < SLIDE_CLOSE_DURATION
        } else {
            elapsed < SLIDE_OPEN_DURATION
                || (!self.slide_open_settled
                    && elapsed < SLIDE_OPEN_DURATION + SLIDE_OPEN_SETTLE_GRACE)
        }
    }

    pub(crate) fn is_close_finished(&self) -> bool {
        self.slide_closing && self.slide_started.elapsed() >= SLIDE_CLOSE_DURATION
    }

    pub(crate) fn is_closing(&self) -> bool {
        self.slide_closing
    }

    #[cfg(test)]
    pub(crate) fn selected_path(&self) -> Option<&Path> {
        self.selected_entry().map(|e| e.path.as_path())
    }

    /// Select `path` in the entry list (prepending it if it wasn't discovered
    /// during the workspace walk, e.g. an absolute path outside the repo) and
    /// kick off rendering immediately.
    pub(crate) fn focus_path(&mut self, path: &Path) {
        // Fast zero-syscall pass: exact path match against already-filtered entries.
        if let Some(pos) = self
            .filtered_indices
            .iter()
            .position(|&idx| self.entries[idx].path == path)
        {
            if pos != self.selected {
                self.selected = pos;
                self.reset_item_cursor();
            }
            self.ensure_current_rendered();
            return;
        }

        // Single canonicalize syscall compared against pre-cached `canonical_path`
        // (avoids O(N) `std::fs::canonicalize` calls on the UI thread).
        let target_canon = std::fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf());
        if let Some(pos) = self
            .filtered_indices
            .iter()
            .position(|&idx| self.entries[idx].canonical_path == target_canon)
        {
            if pos != self.selected {
                self.selected = pos;
                self.reset_item_cursor();
            }
            self.ensure_current_rendered();
            return;
        }

        // Clear any active filter if the file exists in entries but was hidden.
        if let Some(entry_idx) = self
            .entries
            .iter()
            .position(|e| e.path == path || e.canonical_path == target_canon)
        {
            self.filter_active = false;
            self.filter_query.clear();
            self.filtered_indices = (0..self.entries.len()).collect();
            self.selected = entry_idx;
            self.reset_item_cursor();
            self.ensure_current_rendered();
            return;
        }

        // Otherwise build a fresh entry and pin it at the top.
        if let Some(entry) = build_entry_with_canon(path, target_canon, &self.workspace_root, true)
        {
            self.entries.insert(0, entry);
            self.filter_active = false;
            self.filter_query.clear();
            self.filtered_indices = (0..self.entries.len()).collect();
            self.selected = 0;
            self.reset_item_cursor();
            self.ensure_current_rendered();
        }
    }

    pub(crate) fn current_graphic(&self) -> Option<&MediaGraphic> {
        self.current_graphic.as_ref()
    }

    /// Drain completed background scan and render jobs. Returns true when state
    /// changed so the caller knows a repaint is needed.
    pub(crate) fn poll(&mut self) -> bool {
        let mut changed = false;

        if let Some(rx) = &self.scan_rx {
            match rx.try_recv() {
                Ok((gen, discovered)) => {
                    self.scan_rx = None;
                    if gen == self.scan_generation {
                        let preferred = self
                            .selected_entry()
                            .map(|e| e.path.clone())
                            .or_else(|| self.scan_preferred_path.take());
                        self.scan_preferred_path = None;
                        self.apply_discovered_entries(discovered, preferred);
                        changed = true;
                    }
                }
                Err(mpsc::TryRecvError::Empty) => {}
                Err(mpsc::TryRecvError::Disconnected) => {
                    self.scan_rx = None;
                    self.scan_preferred_path = None;
                }
            }
        }

        let current_gen = self.generation.load(Ordering::Relaxed);
        let active_key = self.current_render_key();
        while let Ok(res) = self.result_rx.try_recv() {
            if res.generation != current_gen {
                continue;
            }
            if self.loading_key.as_ref() == Some(&res.key) {
                self.loading_key = None;
            }
            let is_current = active_key.as_ref() == Some(&res.key);
            match res.outcome {
                Ok(mut frame) => {
                    self.next_graphic_key = self.next_graphic_key.wrapping_add(1).max(1);
                    frame.graphic_key = self.next_graphic_key;
                    if let Some(path) = res.key.path() {
                        let meta = self.meta_by_path.entry(path.to_path_buf()).or_default();
                        if let Some(pages) = frame.pdf_pages {
                            meta.pdf_pages = Some(pages);
                            if is_current {
                                self.pdf_page = self.pdf_page.clamp(1, pages.max(1));
                            }
                        }
                        if let Some(dur) = frame.video_duration_secs {
                            meta.video_duration_secs = Some(dur);
                        }
                    }
                    self.insert_cache(res.key, frame);
                    if is_current {
                        self.last_error = None;
                    }
                }
                Err(err) => {
                    if is_current {
                        self.last_error = Some(err);
                    }
                }
            }
            changed = true;
        }
        changed
    }

    pub(crate) fn handle_key(&mut self, key: KeyEvent) -> MediaPreviewAction {
        if self.filter_active {
            match key.code {
                KeyCode::Esc => {
                    self.filter_active = false;
                    self.filter_query.clear();
                    self.apply_filter();
                }
                KeyCode::Enter => {
                    self.filter_active = false;
                }
                KeyCode::Backspace => {
                    self.filter_query.pop();
                    self.apply_filter();
                }
                KeyCode::Char(c) if !key.modifiers.contains(KeyModifiers::CONTROL) => {
                    self.filter_query.push(c);
                    self.apply_filter();
                }
                _ => {}
            }
            return MediaPreviewAction::Continue;
        }

        match key.code {
            KeyCode::Esc | KeyCode::Char('q') => MediaPreviewAction::Close,
            KeyCode::Char('/') => {
                self.filter_active = true;
                MediaPreviewAction::Continue
            }
            KeyCode::Down | KeyCode::Char('j') => {
                self.step_selection(1);
                MediaPreviewAction::Continue
            }
            KeyCode::Up | KeyCode::Char('k') => {
                self.step_selection(-1);
                MediaPreviewAction::Continue
            }
            KeyCode::Right | KeyCode::Char('l') | KeyCode::Char(']') => {
                self.step_media(1, false);
                MediaPreviewAction::Continue
            }
            KeyCode::Left | KeyCode::Char('h') | KeyCode::Char('[') => {
                self.step_media(-1, false);
                MediaPreviewAction::Continue
            }
            KeyCode::PageDown | KeyCode::Char('L') => {
                self.step_media(1, true);
                MediaPreviewAction::Continue
            }
            KeyCode::PageUp | KeyCode::Char('H') => {
                self.step_media(-1, true);
                MediaPreviewAction::Continue
            }
            KeyCode::Char('g') | KeyCode::Home => {
                self.jump_media_edge(false);
                MediaPreviewAction::Continue
            }
            KeyCode::Char('G') | KeyCode::End => {
                self.jump_media_edge(true);
                MediaPreviewAction::Continue
            }
            KeyCode::Char('c') => {
                if self
                    .selected_entry()
                    .is_some_and(|e| e.kind == MediaKind::Video)
                {
                    self.video_contact_sheet = !self.video_contact_sheet;
                    self.ensure_current_rendered();
                }
                MediaPreviewAction::Continue
            }
            KeyCode::Char('f') => {
                self.toggle_layout();
                MediaPreviewAction::Continue
            }
            KeyCode::Char('r') => {
                self.refresh();
                MediaPreviewAction::Continue
            }
            KeyCode::Char('o') => {
                if let Some(entry) = self.selected_entry() {
                    open_externally(&entry.path);
                }
                MediaPreviewAction::Continue
            }
            _ => MediaPreviewAction::Continue,
        }
    }

    pub(crate) fn handle_mouse(&mut self, mouse: MouseEvent) -> MediaPreviewMouseResult {
        // Ignore all clicks/scrolls while the docked split is sliding out so
        // interaction passes straight through to the chat pane underneath.
        if self.slide_closing {
            return MediaPreviewMouseResult::Ignored;
        }
        let col = mouse.column;
        let row = mouse.row;
        let in_outer = rect_contains(self.outer_area, col, row);

        // When docked beside the live chat, let any mouse event outside our
        // split panel pass straight through to the chat / sidebar.
        if self.is_docked() && !in_outer {
            return MediaPreviewMouseResult::Ignored;
        }

        let in_list = self.is_full() && rect_contains(self.list_area, col, row);
        let in_preview = rect_contains(self.preview_area, col, row) || self.is_docked();

        match mouse.kind {
            MouseEventKind::Down(crossterm::event::MouseButton::Left) => {
                if rect_contains(self.buttons.close, col, row) {
                    return MediaPreviewMouseResult::Close;
                }
                if rect_contains(self.buttons.toggle_layout, col, row) {
                    self.toggle_layout();
                    return MediaPreviewMouseResult::Consumed;
                }
                if rect_contains(self.buttons.prev, col, row) {
                    self.step_media(-1, false);
                    return MediaPreviewMouseResult::Consumed;
                }
                if rect_contains(self.buttons.next, col, row) {
                    self.step_media(1, false);
                    return MediaPreviewMouseResult::Consumed;
                }
                if rect_contains(self.buttons.sheet, col, row)
                    && self
                        .selected_entry()
                        .is_some_and(|e| e.kind == MediaKind::Video)
                {
                    self.video_contact_sheet = !self.video_contact_sheet;
                    self.ensure_current_rendered();
                    return MediaPreviewMouseResult::Consumed;
                }
                if in_list {
                    let rel_row = row.saturating_sub(self.list_area.y) as usize;
                    let idx = self.list_scroll_offset + rel_row;
                    if idx < self.filtered_indices.len() && idx != self.selected {
                        self.selected = idx;
                        self.reset_item_cursor();
                        self.ensure_current_rendered();
                    }
                }
                MediaPreviewMouseResult::Consumed
            }
            MouseEventKind::ScrollDown => {
                if in_preview {
                    self.step_media(1, false);
                } else if in_list {
                    self.step_selection(1);
                }
                MediaPreviewMouseResult::Consumed
            }
            MouseEventKind::ScrollUp => {
                if in_preview {
                    self.step_media(-1, false);
                } else if in_list {
                    self.step_selection(-1);
                }
                MediaPreviewMouseResult::Consumed
            }
            _ => {
                if self.is_full() {
                    MediaPreviewMouseResult::Consumed
                } else {
                    MediaPreviewMouseResult::Ignored
                }
            }
        }
    }

    pub(crate) fn render(&mut self, frame: &mut Frame, area: Rect, theme: &Theme) {
        self.current_graphic = None;
        self.outer_area = area;
        self.list_area = Rect::default();
        self.preview_area = Rect::default();
        self.buttons = ToolbarButtons::default();

        if area.width == 0 || area.height == 0 {
            return;
        }

        let outer = Layout::default()
            .direction(Direction::Vertical)
            .constraints([Constraint::Min(5), Constraint::Length(1)])
            .split(area);
        let body = outer[0];
        let footer_area = outer[1];

        let list_w = (((body.width as usize * 32) / 100).clamp(24, 48) as u16).min(body.width);
        let panes = Layout::default()
            .direction(Direction::Horizontal)
            .constraints([Constraint::Length(list_w), Constraint::Min(20)])
            .split(body);

        self.render_file_list(frame, panes[0], theme);
        self.render_media_pane(frame, panes[1], theme);
        self.render_footer(frame, footer_area, theme);
    }

    /// Render the compact side-by-side docked preview panel next to the live
    /// chat. Keeps clickable toolbar buttons (`◀`, `▶`, `3x3`, `⤢ Full`, `×`)
    /// so the user can turn PDF pages, scrub videos, or expand full-screen with
    /// the mouse without ever leaving live-send.
    pub(crate) fn render_docked(&mut self, frame: &mut Frame, area: Rect, theme: &Theme) {
        self.current_graphic = None;
        self.outer_area = area;
        self.list_area = Rect::default();
        self.preview_area = Rect::default();
        self.buttons = ToolbarButtons::default();

        if area.width == 0 || area.height == 0 {
            return;
        }

        self.render_media_pane(frame, area, theme);
        if !self.slide_closing && self.docked_slide_progress() >= 1.0 {
            self.slide_open_settled = true;
        }
    }

    fn kind_color(kind: MediaKind, theme: &Theme) -> Color {
        match kind {
            MediaKind::Image => theme.branch,
            MediaKind::Pdf => theme.help_key,
            MediaKind::Video => theme.sandbox,
        }
    }

    fn render_file_list(&mut self, frame: &mut Frame, area: Rect, theme: &Theme) {
        let list_bg = theme.sidebar_bg();
        let title = Line::from(vec![
            Span::styled(" Media ", Style::default().fg(theme.title).bold()),
            Span::styled(
                format!("({})", self.filtered_indices.len()),
                Style::default().fg(theme.dimmed),
            ),
            Span::styled(" · ", Style::default().fg(theme.chrome_border())),
            Span::styled(
                format!("{} ", self.session_title),
                Style::default().fg(theme.secondary_text()),
            ),
        ]);
        let block = Block::default()
            .borders(Borders::TOP | Borders::LEFT | Borders::BOTTOM)
            .border_type(BorderType::Rounded)
            .border_style(Style::default().fg(theme.accent))
            .style(Style::default().bg(list_bg))
            .title(title);
        let inner = block.inner(area);
        frame.render_widget(block, area);

        let (list_rect, filter_rect) = if self.filter_active || !self.filter_query.is_empty() {
            let chunks = Layout::default()
                .direction(Direction::Vertical)
                .constraints([Constraint::Min(1), Constraint::Length(1)])
                .split(inner);
            (chunks[0], Some(chunks[1]))
        } else {
            (inner, None)
        };
        self.list_area = list_rect;

        if self.filtered_indices.is_empty() {
            let pad_top = list_rect.height.saturating_sub(5) / 2;
            let mut msg = vec![Line::from(""); pad_top as usize];
            if self.entries.is_empty() {
                if self.scan_rx.is_some() {
                    msg.push(Line::from(Span::styled(
                        "Scanning workspace…",
                        Style::default().fg(theme.hint),
                    )));
                } else {
                    msg.extend([
                        Line::from(Span::styled(
                            "No media in workspace",
                            Style::default().fg(theme.text).bold(),
                        )),
                        Line::from(Span::styled(
                            "Images, PDFs, and videos appear here.",
                            Style::default().fg(theme.dimmed),
                        )),
                        Line::from(""),
                        Line::from(vec![
                            Span::styled("Press ", Style::default().fg(theme.dimmed)),
                            Span::styled(
                                " r ",
                                Style::default()
                                    .fg(theme.help_key)
                                    .bg(theme.keycap_bg())
                                    .bold(),
                            ),
                            Span::styled(" to rescan", Style::default().fg(theme.secondary_text())),
                        ]),
                    ]);
                }
            } else {
                msg.push(Line::from(Span::styled(
                    "No matching media",
                    Style::default().fg(theme.dimmed),
                )));
            }
            frame.render_widget(
                Paragraph::new(msg)
                    .alignment(Alignment::Center)
                    .style(Style::default().bg(list_bg)),
                list_rect,
            );
        } else {
            let visible_h = list_rect.height as usize;
            if visible_h > 0 {
                if self.selected < self.list_scroll_offset {
                    self.list_scroll_offset = self.selected;
                } else if self.selected >= self.list_scroll_offset + visible_h {
                    self.list_scroll_offset = self.selected + 1 - visible_h;
                }
            }

            let mut lines = Vec::with_capacity(visible_h);
            for (rel, &entry_idx) in self
                .filtered_indices
                .iter()
                .skip(self.list_scroll_offset)
                .take(visible_h)
                .enumerate()
            {
                let abs = self.list_scroll_offset + rel;
                let entry = &self.entries[entry_idx];
                let is_sel = abs == self.selected;
                let tag_color = Self::kind_color(entry.kind, theme);
                let row_bg = if is_sel {
                    theme.session_selection
                } else {
                    list_bg
                };
                let style_with_bg = |st: Style| st.bg(row_bg);

                let rail = if is_sel { "▎" } else { " " };
                let star = if entry.from_chat { "★ " } else { "  " };
                // Reserve: rail (1) + star (2) + badge (4) + right breathing room (1) = 8 cols.
                let max_name = (list_rect.width as usize).saturating_sub(8);
                let name = truncate_left(&entry.display_path, max_name);
                let star_style = if entry.from_chat {
                    let st = Style::default().fg(theme.help_key);
                    if is_sel {
                        st.bold()
                    } else {
                        st
                    }
                } else {
                    Style::default().fg(theme.dimmed)
                };
                let badge_style = if is_sel {
                    Style::default().fg(tag_color).bold()
                } else {
                    Style::default().fg(tag_color)
                };
                let name_style = if is_sel {
                    Style::default().fg(theme.text).bold()
                } else if entry.from_chat {
                    Style::default().fg(theme.text)
                } else {
                    Style::default().fg(theme.secondary_text())
                };

                let spans = vec![
                    Span::styled(
                        rail,
                        style_with_bg(Style::default().fg(if is_sel {
                            theme.accent
                        } else {
                            theme.chrome_border()
                        })),
                    ),
                    Span::styled(star, style_with_bg(star_style)),
                    Span::styled(format!("{} ", entry.kind.tag()), style_with_bg(badge_style)),
                    Span::styled(name, style_with_bg(name_style)),
                ];
                let mut line = Line::from(spans);
                let pad = (list_rect.width as usize).saturating_sub(line.width());
                if pad > 0 {
                    line.spans
                        .push(Span::styled(" ".repeat(pad), Style::default().bg(row_bg)));
                }
                lines.push(line);
            }
            frame.render_widget(
                Paragraph::new(lines).style(Style::default().bg(list_bg)),
                list_rect,
            );
        }

        if let Some(frect) = filter_rect {
            let bar_bg = theme.keycap_bg();
            let cursor_suffix = if self.filter_active { "▏" } else { "" };
            let mut line = Line::from(vec![
                Span::styled(" /", Style::default().fg(theme.search).bg(bar_bg).bold()),
                Span::styled(
                    format!("{}{}", self.filter_query, cursor_suffix),
                    Style::default().fg(theme.text).bg(bar_bg),
                ),
            ]);
            let pad = (frect.width as usize).saturating_sub(line.width());
            if pad > 0 {
                line.spans
                    .push(Span::styled(" ".repeat(pad), Style::default().bg(bar_bg)));
            }
            frame.render_widget(Paragraph::new(line), frect);
        }
    }

    fn render_media_pane(&mut self, frame: &mut Frame, area: Rect, theme: &Theme) {
        let pane_border_color = if self.is_docked() {
            theme.accent
        } else {
            theme.border
        };

        let card_bg = if self.is_docked() {
            theme.sidebar_bg()
        } else {
            theme.background
        };

        let Some(entry) = self.selected_entry().cloned() else {
            let block = Block::default()
                .borders(Borders::ALL)
                .border_type(BorderType::Rounded)
                .border_style(Style::default().fg(pane_border_color))
                .style(Style::default().bg(card_bg))
                .title(Span::styled(" Preview ", Style::default().fg(theme.hint)));
            let inner = block.inner(area);
            frame.render_widget(block, area);
            self.preview_area = inner;
            let pad_top = inner.height / 2;
            let mut lines = vec![Line::from(""); pad_top as usize];
            lines.push(Line::from(Span::styled(
                "Select an image, PDF, or video on the left.",
                Style::default().fg(theme.dimmed),
            )));
            frame.render_widget(Paragraph::new(lines).alignment(Alignment::Center), inner);
            return;
        };

        let meta = self
            .meta_by_path
            .get(&entry.path)
            .copied()
            .unwrap_or_default();
        let detail_text = match entry.kind {
            MediaKind::Image => format_bytes(entry.size_bytes),
            MediaKind::Pdf => meta
                .pdf_pages
                .map(|p| format!("Page {}/{}", self.pdf_page, p))
                .unwrap_or_else(|| format!("Page {}", self.pdf_page)),
            MediaKind::Video => {
                if self.video_contact_sheet {
                    "Contact Sheet 3x3".to_string()
                } else if let Some(dur) = meta.video_duration_secs {
                    format!(
                        "{} / {}",
                        format_timestamp(self.video_pos_secs),
                        format_timestamp(dur)
                    )
                } else {
                    format_timestamp(self.video_pos_secs)
                }
            }
        };
        let detail_color = match entry.kind {
            MediaKind::Image => theme.hint,
            MediaKind::Pdf | MediaKind::Video => theme.help_key,
        };
        let header_title = Line::from(vec![
            Span::raw(" "),
            Span::styled(
                entry.kind.tag(),
                Style::default()
                    .fg(Self::kind_color(entry.kind, theme))
                    .bold(),
            ),
            Span::styled(" · ", Style::default().fg(theme.border)),
            Span::styled(
                entry.display_path.clone(),
                Style::default().fg(theme.text).bold(),
            ),
            Span::styled(" · ", Style::default().fg(theme.border)),
            Span::styled(format!("{detail_text} "), Style::default().fg(detail_color)),
        ]);

        let block = Block::default()
            .borders(Borders::ALL)
            .border_type(BorderType::Rounded)
            .border_style(Style::default().fg(pane_border_color))
            .style(Style::default().bg(card_bg))
            .title(header_title);
        let inner = block.inner(area);
        frame.render_widget(block, area);
        self.preview_area = inner;

        if inner.width < 4 || inner.height < 2 {
            return;
        }

        // Top 1-line interactive toolbar with clickable controls (works in both
        // docked split mode while live-send owns the keyboard and full mode).
        let (toolbar_rect, body_rect) = if inner.height >= 3 {
            let chunks = Layout::default()
                .direction(Direction::Vertical)
                .constraints([Constraint::Length(1), Constraint::Min(1)])
                .split(inner);
            (Some(chunks[0]), chunks[1])
        } else {
            (None, inner)
        };
        if let Some(trect) = toolbar_rect {
            self.render_toolbar(frame, trect, &entry, theme);
        }

        let Some(key) = self.current_render_key() else {
            return;
        };

        let term_area = frame.area();
        if let Some(rendered) = self.cache.get(&key) {
            if self.kitty_enabled {
                // Reserve the bottom line for dimensions / format metadata and
                // draw the crisp PNG centered in the canvas above it.
                let (canvas, info_rect) = if body_rect.height >= 2 {
                    let chunks = Layout::default()
                        .direction(Direction::Vertical)
                        .constraints([Constraint::Min(1), Constraint::Length(1)])
                        .split(body_rect);
                    (chunks[0], Some(chunks[1]))
                } else {
                    (body_rect, None)
                };
                if let Some(irect) = info_rect {
                    let bar_bg = theme.pill_bg();
                    let sep =
                        Span::styled(" · ", Style::default().fg(theme.chrome_border()).bg(bar_bg));
                    let mut spans = vec![
                        Span::styled(
                            format!(" {} ", entry.kind.tag()),
                            Style::default()
                                .fg(Self::kind_color(entry.kind, theme))
                                .bg(theme.keycap_bg())
                                .bold(),
                        ),
                        sep.clone(),
                        Span::styled(
                            format!("{}×{} px", rendered.width, rendered.height),
                            Style::default().fg(theme.text).bg(bar_bg),
                        ),
                        sep.clone(),
                        Span::styled(
                            format_bytes(entry.size_bytes),
                            Style::default().fg(theme.secondary_text()).bg(bar_bg),
                        ),
                    ];
                    if entry.from_chat {
                        spans.push(sep);
                        spans.push(Span::styled(
                            " ★ chat ",
                            Style::default()
                                .fg(theme.help_key)
                                .bg(theme.keycap_bg())
                                .bold(),
                        ));
                    }
                    frame.render_widget(
                        Paragraph::new(Line::from(spans))
                            .alignment(Alignment::Center)
                            .style(Style::default().bg(bar_bg)),
                        irect,
                    );
                }
                if canvas.width >= 2
                    && canvas.height >= 1
                    && !self.slide_closing
                    && (!self.is_docked()
                        || self.docked_slide_progress() >= DOCKED_GRAPHIC_PROGRESS_THRESHOLD)
                {
                    let (cw, ch) = match self.cached_cell_aspect {
                        Some((w, h, cw, ch)) if w == term_area.width && h == term_area.height => {
                            (cw, ch)
                        }
                        _ => {
                            let (cw, ch) = terminal_cell_pixel_aspect();
                            self.cached_cell_aspect =
                                Some((term_area.width, term_area.height, cw, ch));
                            (cw, ch)
                        }
                    };
                    let (x, y, cols, rows) =
                        fit_image_rect(canvas, rendered.width, rendered.height, cw, ch);
                    if cols > 0 && rows > 0 {
                        self.current_graphic = Some(MediaGraphic {
                            key: rendered.graphic_key,
                            x,
                            y,
                            cols,
                            rows,
                            png_b64: Arc::clone(&rendered.png_b64),
                        });
                    }
                }
            } else {
                let pad_top = body_rect.height.saturating_sub(6) / 2;
                let mut fallback = vec![Line::from(""); pad_top as usize];
                fallback.extend([
                    Line::from(entry.display_path.clone())
                        .style(Style::default().fg(theme.text).bold()),
                    Line::from(vec![
                        Span::styled(
                            entry.kind.tag(),
                            Style::default()
                                .fg(Self::kind_color(entry.kind, theme))
                                .bold(),
                        ),
                        Span::styled(" · ", Style::default().fg(theme.border)),
                        Span::styled(
                            format!("{}×{} px", rendered.width, rendered.height),
                            Style::default().fg(theme.dimmed),
                        ),
                        Span::styled(" · ", Style::default().fg(theme.border)),
                        Span::styled(
                            format_bytes(entry.size_bytes),
                            Style::default().fg(theme.dimmed),
                        ),
                    ]),
                    Line::from(""),
                    Line::from("Inline graphics require Ghostty, Kitty, or WezTerm.")
                        .style(Style::default().fg(theme.hint)),
                    Line::from(vec![
                        Span::styled("Over SSH, set ", Style::default().fg(theme.dimmed)),
                        Span::styled(
                            "GATO_KITTY_ICONS=1",
                            Style::default().fg(theme.help_key).bold(),
                        ),
                        Span::styled(
                            " if auto-detection misses your terminal.",
                            Style::default().fg(theme.dimmed),
                        ),
                    ]),
                ]);
                frame.render_widget(
                    Paragraph::new(fallback).alignment(Alignment::Center),
                    body_rect,
                );
            }
        } else if self.loading_key.as_ref() == Some(&key) {
            let status = match &key {
                RenderKey::Image(_) => "Loading image...",
                RenderKey::Pdf { .. } => "Rendering PDF page...",
                RenderKey::VideoFrame { .. } => "Extracting video frame...",
                RenderKey::VideoSheet(_) => "Generating 3x3 contact sheet...",
            };
            let pad_top = body_rect.height / 2;
            let mut lines = vec![Line::from(""); pad_top as usize];
            lines.push(Line::from(vec![
                Span::styled("◌ ", Style::default().fg(theme.accent)),
                Span::styled(status, Style::default().fg(theme.hint)),
            ]));
            frame.render_widget(
                Paragraph::new(lines).alignment(Alignment::Center),
                body_rect,
            );
        } else if let Some(err) = &self.last_error {
            let pad_top = body_rect.height.saturating_sub(4) / 2;
            let mut lines = vec![Line::from(""); pad_top as usize];
            lines.extend([
                Line::from("✕ Preview unavailable").style(Style::default().fg(theme.error).bold()),
                Line::from(""),
                Line::from(err.clone()).style(Style::default().fg(theme.dimmed)),
            ]);
            frame.render_widget(
                Paragraph::new(lines)
                    .alignment(Alignment::Center)
                    .wrap(Wrap { trim: true }),
                body_rect,
            );
        }
    }

    fn render_toolbar(&mut self, frame: &mut Frame, area: Rect, entry: &MediaEntry, theme: &Theme) {
        if area.width < 10 || area.height == 0 {
            return;
        }
        let mut x = area.x;
        let y = area.y;
        let max_x = area.right();
        let mut spans: Vec<Span<'static>> = Vec::new();
        let bar_bg = theme.sidebar_bg();
        let spacer_style = Style::default().bg(bar_bg);
        let btn_style = Style::default().fg(theme.text).bg(theme.keycap_bg());
        let sheet_btn_style = Style::default().fg(theme.help_key).bg(theme.keycap_bg());
        let layout_btn_style = Style::default().fg(theme.title).bg(theme.pill_bg()).bold();
        let active_btn_style = Style::default()
            .fg(theme.background)
            .bg(theme.accent)
            .bold();
        let close_style = Style::default()
            .fg(theme.error)
            .bg(theme.keycap_bg())
            .bold();

        let push_btn = |x: &mut u16,
                        spans: &mut Vec<Span<'static>>,
                        label: &'static str,
                        style: Style,
                        target: &mut Rect| {
            let w = unicode_width::UnicodeWidthStr::width(label) as u16;
            if x.saturating_add(w) > max_x {
                return;
            }
            *target = Rect::new(*x, y, w, 1);
            spans.push(Span::styled(label, style));
            *x = x.saturating_add(w);
            if *x < max_x {
                spans.push(Span::styled(" ", spacer_style));
                *x = x.saturating_add(1);
            }
        };

        let (prev_label, next_label) = match entry.kind {
            MediaKind::Pdf => (" ◀ Pg ", " Pg ▶ "),
            MediaKind::Video => (" ◀ -5s ", " +5s ▶ "),
            MediaKind::Image => (" ◀ Prev ", " Next ▶ "),
        };
        push_btn(
            &mut x,
            &mut spans,
            prev_label,
            btn_style,
            &mut self.buttons.prev,
        );
        push_btn(
            &mut x,
            &mut spans,
            next_label,
            btn_style,
            &mut self.buttons.next,
        );
        if entry.kind == MediaKind::Video {
            let st = if self.video_contact_sheet {
                active_btn_style
            } else {
                sheet_btn_style
            };
            push_btn(&mut x, &mut spans, " 3x3 ", st, &mut self.buttons.sheet);
        }

        let toggle_label = if self.is_docked() {
            " ⤢ Full "
        } else {
            " ◫ Split "
        };
        let close_label = " × ";
        let toggle_w = unicode_width::UnicodeWidthStr::width(toggle_label) as u16;
        let close_w = unicode_width::UnicodeWidthStr::width(close_label) as u16;
        let right_total = toggle_w.saturating_add(1).saturating_add(close_w);
        if x.saturating_add(right_total) <= max_x {
            let pad = max_x.saturating_sub(x).saturating_sub(right_total);
            if pad > 0 {
                spans.push(Span::styled(" ".repeat(pad as usize), spacer_style));
                x = x.saturating_add(pad);
            }
            push_btn(
                &mut x,
                &mut spans,
                toggle_label,
                layout_btn_style,
                &mut self.buttons.toggle_layout,
            );
            if x.saturating_add(close_w) <= max_x {
                self.buttons.close = Rect::new(x, y, close_w, 1);
                spans.push(Span::styled(close_label, close_style));
                x = x.saturating_add(close_w);
            }
        }
        if x < max_x {
            spans.push(Span::styled(" ".repeat((max_x - x) as usize), spacer_style));
        }

        frame.render_widget(Paragraph::new(Line::from(spans)).style(spacer_style), area);
    }

    fn render_footer(&self, frame: &mut Frame, area: Rect, theme: &Theme) {
        let bar_bg = theme.sidebar_bg();
        let cap_bg = theme.keycap_bg();
        let items: &[(&str, &str)] = match self.selected_entry().map(|e| e.kind) {
            Some(MediaKind::Pdf) => &[
                ("j/k", "Files"),
                ("h/l", "Page"),
                ("H/L", "±5 Pages"),
                ("g/G", "First/Last"),
                ("f", "Split"),
                ("/", "Filter"),
                ("r", "Refresh"),
                ("o", "Open"),
                ("Esc", "Close"),
            ],
            Some(MediaKind::Video) => &[
                ("j/k", "Files"),
                ("h/l", "Scrub"),
                ("H/L", "Fine"),
                ("c", "Contact Sheet"),
                ("f", "Split"),
                ("/", "Filter"),
                ("r", "Refresh"),
                ("o", "Open"),
                ("Esc", "Close"),
            ],
            _ => &[
                ("j/k", "Files"),
                ("f", "Split"),
                ("/", "Filter"),
                ("r", "Refresh"),
                ("o", "Open"),
                ("Esc", "Close"),
            ],
        };
        let mut spans = Vec::with_capacity(items.len() * 4 + 1);
        spans.push(Span::styled(" ", Style::default().bg(bar_bg)));
        for (idx, (key, label)) in items.iter().enumerate() {
            if idx > 0 {
                spans.push(Span::styled("  ", Style::default().bg(bar_bg)));
            }
            spans.push(Span::styled(
                format!(" {key} "),
                Style::default().fg(theme.help_key).bg(cap_bg).bold(),
            ));
            spans.push(Span::styled(
                format!(" {label}"),
                Style::default().fg(theme.secondary_text()).bg(bar_bg),
            ));
        }
        frame.render_widget(
            Paragraph::new(Line::from(spans)).style(Style::default().bg(bar_bg)),
            area,
        );
    }

    fn selected_entry(&self) -> Option<&MediaEntry> {
        let idx = *self.filtered_indices.get(self.selected)?;
        self.entries.get(idx)
    }

    fn current_render_key(&self) -> Option<RenderKey> {
        let entry = self.selected_entry()?;
        Some(match entry.kind {
            MediaKind::Image => RenderKey::Image(entry.path.clone()),
            MediaKind::Pdf => RenderKey::Pdf {
                path: entry.path.clone(),
                page: self.pdf_page.max(1),
            },
            MediaKind::Video => {
                if self.video_contact_sheet {
                    RenderKey::VideoSheet(entry.path.clone())
                } else {
                    RenderKey::VideoFrame {
                        path: entry.path.clone(),
                        secs_tenths: (self.video_pos_secs.max(0.0) * 10.0).round() as u32,
                    }
                }
            }
        })
    }

    fn step_selection(&mut self, delta: isize) {
        if self.filtered_indices.is_empty() {
            return;
        }
        let len = self.filtered_indices.len() as isize;
        let next = (self.selected as isize + delta).clamp(0, len - 1) as usize;
        if next != self.selected {
            self.selected = next;
            self.reset_item_cursor();
            self.ensure_current_rendered();
        }
    }

    fn step_media(&mut self, dir: i32, alt_step: bool) {
        let Some(entry) = self.selected_entry().cloned() else {
            return;
        };
        let meta = self
            .meta_by_path
            .get(&entry.path)
            .copied()
            .unwrap_or_default();
        match entry.kind {
            MediaKind::Image => self.step_selection(dir as isize),
            MediaKind::Pdf => {
                let step = if alt_step { 5 } else { 1 };
                let max_page = meta.pdf_pages.unwrap_or(u32::MAX);
                let next = if dir < 0 {
                    self.pdf_page.saturating_sub(step).max(1)
                } else {
                    self.pdf_page.saturating_add(step).min(max_page)
                };
                if next != self.pdf_page {
                    self.pdf_page = next;
                    self.ensure_current_rendered();
                }
            }
            MediaKind::Video => {
                if self.video_contact_sheet {
                    self.video_contact_sheet = false;
                }
                let dur = meta.video_duration_secs.unwrap_or(600.0);
                let step = if alt_step {
                    1.0
                } else if dur > 100.0 {
                    (dur / 20.0).round().max(5.0)
                } else {
                    5.0
                };
                let next =
                    (self.video_pos_secs + f64::from(dir) * step).clamp(0.0, (dur - 0.1).max(0.0));
                if (next - self.video_pos_secs).abs() > 0.01 {
                    self.video_pos_secs = next;
                    self.ensure_current_rendered();
                }
            }
        }
    }

    fn jump_media_edge(&mut self, to_end: bool) {
        let Some(entry) = self.selected_entry().cloned() else {
            return;
        };
        let meta = self
            .meta_by_path
            .get(&entry.path)
            .copied()
            .unwrap_or_default();
        match entry.kind {
            MediaKind::Image => {
                if !self.filtered_indices.is_empty() {
                    self.selected = if to_end {
                        self.filtered_indices.len() - 1
                    } else {
                        0
                    };
                    self.reset_item_cursor();
                    self.ensure_current_rendered();
                }
            }
            MediaKind::Pdf => {
                let target = if to_end {
                    meta.pdf_pages.unwrap_or(self.pdf_page).max(1)
                } else {
                    1
                };
                if target != self.pdf_page {
                    self.pdf_page = target;
                    self.ensure_current_rendered();
                }
            }
            MediaKind::Video => {
                self.video_contact_sheet = false;
                let target = if to_end {
                    meta.video_duration_secs
                        .map(|d| (d - 0.5).max(0.0))
                        .unwrap_or(self.video_pos_secs)
                } else {
                    0.0
                };
                if (target - self.video_pos_secs).abs() > 0.01 {
                    self.video_pos_secs = target;
                    self.ensure_current_rendered();
                }
            }
        }
    }

    fn reset_item_cursor(&mut self) {
        self.pdf_page = 1;
        self.video_pos_secs = 0.0;
        self.video_contact_sheet = false;
        self.last_error = None;
    }

    fn apply_filter(&mut self) {
        let prev_path = self.selected_entry().map(|e| e.path.clone());
        self.apply_filter_with_preferred(prev_path.as_deref());
    }

    fn apply_filter_with_preferred(&mut self, preferred_path: Option<&Path>) {
        let q = self.filter_query.trim().to_ascii_lowercase();
        self.filtered_indices = self
            .entries
            .iter()
            .enumerate()
            .filter(|(_, e)| {
                q.is_empty()
                    || e.display_path.to_ascii_lowercase().contains(&q)
                    || e.kind.tag().to_ascii_lowercase().contains(&q)
            })
            .map(|(i, _)| i)
            .collect();
        self.selected = preferred_path
            .and_then(|p| {
                self.filtered_indices
                    .iter()
                    .position(|&idx| self.entries[idx].path == p)
            })
            .unwrap_or(0);
        self.list_scroll_offset = 0;
        self.ensure_current_rendered();
    }

    fn refresh(&mut self) {
        let prev_path = self.selected_entry().map(|e| e.path.clone());
        // Invalidate any in-flight background worker so pre-refresh bytes or
        // errors cannot land after the cache/metadata reset.
        self.generation.fetch_add(1, Ordering::Release);
        self.worker.cancel_pending();
        self.loading_key = None;
        self.cache.clear();
        self.cache_order.clear();
        self.cache_bytes = 0;
        self.meta_by_path.clear();
        self.last_error = None;
        self.start_discovery_scan(prev_path);
    }

    fn ensure_current_rendered(&mut self) {
        let Some(key) = self.current_render_key() else {
            if self.loading_key.take().is_some() {
                self.generation.fetch_add(1, Ordering::Release);
                self.worker.cancel_pending();
            }
            return;
        };
        if self.cache.contains_key(&key) {
            self.touch_cache(&key);
            if self.loading_key.take().is_some() {
                // Cancel any prior in-flight worker so its late completion
                // cannot overwrite `last_error` or `pdf_page` for this item.
                self.generation.fetch_add(1, Ordering::Release);
                self.worker.cancel_pending();
            }
            self.last_error = None;
            return;
        }
        if self.loading_key.as_ref() == Some(&key) {
            return;
        }
        let gen = self.generation.fetch_add(1, Ordering::AcqRel) + 1;
        self.loading_key = Some(key.clone());
        self.last_error = None;

        let known_meta = key
            .path()
            .and_then(|p| self.meta_by_path.get(p).copied())
            .unwrap_or_default();

        self.worker.submit(PendingRenderJob {
            generation: gen,
            key,
            known_meta,
        });
    }

    fn touch_cache(&mut self, key: &RenderKey) {
        if let Some(pos) = self.cache_order.iter().position(|k| k == key) {
            if let Some(existing) = self.cache_order.remove(pos) {
                self.cache_order.push_back(existing);
            }
        }
    }

    fn insert_cache(&mut self, key: RenderKey, frame: RenderedFrame) {
        let frame_bytes = frame.png_b64.len();
        if let Some(old) = self.cache.remove(&key) {
            self.cache_bytes = self.cache_bytes.saturating_sub(old.png_b64.len());
            self.touch_cache(&key);
        } else {
            self.cache_order.push_back(key.clone());
        }
        self.cache.insert(key.clone(), frame);
        self.cache_bytes = self.cache_bytes.saturating_add(frame_bytes);

        while self.cache_order.len() > MAX_CACHE_ENTRIES
            || (self.cache_bytes > MAX_CACHE_TOTAL_BYTES && self.cache_order.len() > 1)
        {
            if let Some(oldest) = self.cache_order.pop_front() {
                if oldest == key {
                    self.cache_order.push_back(oldest);
                    break;
                }
                if let Some(evicted) = self.cache.remove(&oldest) {
                    self.cache_bytes = self.cache_bytes.saturating_sub(evicted.png_b64.len());
                }
            } else {
                break;
            }
        }
    }
}

impl RenderKey {
    fn path(&self) -> Option<&Path> {
        Some(match self {
            Self::Image(p)
            | Self::Pdf { path: p, .. }
            | Self::VideoFrame { path: p, .. }
            | Self::VideoSheet(p) => p,
        })
    }
}

/// Discover media files in `root`, pinning any existing files mentioned in
/// `chat_text` at the top (most recently mentioned first), followed by all
/// workspace media files sorted newest-modified first.
pub(crate) fn discover_media_files(root: &Path, chat_text: &str) -> Vec<MediaEntry> {
    let mut seen: HashSet<PathBuf> = HashSet::new();
    let mut out = Vec::new();

    // 1. Paths mentioned in the agent's recent output (most recent first).
    //    Reuses canonical paths computed during extraction (zero double canonicalize).
    for (path, canon) in extract_media_paths_with_canon(chat_text, root) {
        if !seen.insert(canon.clone()) {
            continue;
        }
        if let Some(entry) = build_entry_with_canon(&path, canon, root, true) {
            out.push(entry);
        }
    }

    // 2. Bounded BFS walk of workspace root for images/PDFs/videos.
    let mut workspace_entries = Vec::new();
    let mut queue = VecDeque::new();
    if root.is_dir() {
        queue.push_back((root.to_path_buf(), 0usize));
    }
    let mut visited = 0usize;
    while let Some((dir, depth)) = queue.pop_front() {
        if workspace_entries.len() >= MAX_MEDIA_FILES || visited >= MAX_WALK_ENTRIES {
            break;
        }
        let Ok(read_dir) = std::fs::read_dir(&dir) else {
            continue;
        };
        for item in read_dir.flatten() {
            visited += 1;
            if visited >= MAX_WALK_ENTRIES || workspace_entries.len() >= MAX_MEDIA_FILES {
                break;
            }
            let path = item.path();
            let Ok(ft) = item.file_type() else {
                continue;
            };
            if ft.is_dir() {
                if depth < MAX_WALK_DEPTH {
                    let name = item.file_name();
                    let name_s = name.to_string_lossy();
                    if !SKIP_DIRS.contains(&name_s.as_ref()) {
                        queue.push_back((path, depth + 1));
                    }
                }
            } else if ft.is_file() && MediaKind::from_path(&path).is_some() {
                let canon = std::fs::canonicalize(&path).unwrap_or_else(|_| path.clone());
                if seen.insert(canon.clone()) {
                    if let Some(entry) = build_entry_with_canon(&path, canon, root, false) {
                        workspace_entries.push(entry);
                    }
                }
            }
        }
    }

    // Newest-modified workspace files first so newly generated plots/PDFs sit at top.
    workspace_entries.sort_by(|a, b| {
        b.modified_secs
            .cmp(&a.modified_secs)
            .then_with(|| a.display_path.cmp(&b.display_path))
    });
    out.extend(workspace_entries);
    out
}

fn is_leading_wrapper(c: char) -> bool {
    matches!(
        c,
        '"' | '\''
            | '`'
            | '('
            | '['
            | '{'
            | '<'
            | ','
            | ';'
            | ':'
            | '!'
            | '?'
            | '*'
            | '（'
            | '「'
            | '『'
            | '【'
            | '《'
            | '，'
            | '；'
            | '：'
            | '、'
    )
}

fn is_trailing_wrapper(c: char) -> bool {
    matches!(
        c,
        '"' | '\''
            | '`'
            | ')'
            | ']'
            | '}'
            | '>'
            | ','
            | ';'
            | ':'
            | '!'
            | '?'
            | '*'
            | '.'
            | '）'
            | '」'
            | '』'
            | '】'
            | '》'
            | '，'
            | '。'
            | '；'
            | '：'
            | '！'
            | '？'
            | '、'
    )
}

/// Strip outer wrappers, `file://`, `#fragment`, `?query`, and trailing dots
/// from a single candidate media path without allocating. Returns `None` if
/// the cleaned slice does not end in a recognized media extension.
fn clean_media_path_slice(token: &str) -> Option<&str> {
    let mut cleaned = token
        .trim_start_matches(|c: char| is_leading_wrapper(c) || c == ')' || c == ']' || c == '}')
        .trim_end_matches(|c: char| is_trailing_wrapper(c) || c == '(' || c == '[' || c == '{');
    if cleaned.is_empty() {
        return None;
    }

    // Strip `file://` (or `file://localhost`) prefix and optional `#fragment` / `?query`.
    if let Some(rest) = cleaned.strip_prefix("file://") {
        cleaned = rest
            .strip_prefix("localhost")
            .filter(|s| s.starts_with('/'))
            .unwrap_or(rest);
    } else if cleaned.contains("://") {
        return None;
    }
    if let Some((base, _)) = cleaned.split_once('#') {
        cleaned = base;
    }
    if let Some((base, _)) = cleaned.split_once('?') {
        cleaned = base;
    }
    cleaned = cleaned.trim_end_matches('.');
    if cleaned.is_empty() {
        return None;
    }

    // Validate the media extension BEFORE allocating `PathBuf` or reading `$HOME`.
    MediaKind::from_path(Path::new(cleaned))?;
    Some(cleaned)
}

/// Resolve a cleaned media path slice to an existing file on disk.
fn resolve_cleaned_media_slice(cleaned: &str, root: &Path) -> Option<PathBuf> {
    let resolved = if let Some(rest) = cleaned.strip_prefix("~/") {
        std::env::var_os("HOME").map(|h| PathBuf::from(h).join(rest))?
    } else {
        let p = Path::new(cleaned);
        if p.is_absolute() {
            if !p.is_file() {
                return None;
            }
            return Some(p.to_path_buf());
        }
        root.join(p)
    };
    if resolved.is_file() {
        Some(resolved)
    } else {
        None
    }
}

/// Zero-allocation existence check for absolute paths (and minimal join for
/// relative/`~/` paths) used by `extract_media_token_col_spans`.
fn cleaned_media_slice_exists(cleaned: &str, root: &Path) -> bool {
    if let Some(rest) = cleaned.strip_prefix("~/") {
        std::env::var_os("HOME").is_some_and(|h| PathBuf::from(h).join(rest).is_file())
    } else {
        let p = Path::new(cleaned);
        if p.is_absolute() {
            p.is_file()
        } else {
            root.join(p).is_file()
        }
    }
}

/// For a token containing `](`, return the byte index of the closing `)` whose
/// target resolves to an existing media file. Tries the first `)` after `](`
/// first (handles `[plot](a.png)(2)`) and falls back to `rfind(')')` (handles
/// filenames containing parentheses like `[plot](plot(1).png)`).
fn resolve_markdown_target_close(
    token: &str,
    open: usize,
    root: &Path,
) -> Option<(usize, PathBuf)> {
    let after = open + 2;
    let first_close = token[after..].find(')').map(|rel| after + rel);
    let last_close = token.rfind(')');

    if let Some(close) = first_close {
        if after < close {
            if let Some(p) = resolve_media_token(&token[after..close], root) {
                return Some((close, p));
            }
        }
    }
    if let Some(close) = last_close {
        if after < close && Some(close) != first_close {
            if let Some(p) = resolve_media_token(&token[after..close], root) {
                return Some((close, p));
            }
        }
    }
    None
}

/// Resolve a single candidate token (which may be a relative/absolute path,
/// `~/...`, `file:///...`, or markdown `[label](target)`) to an existing media
/// file on disk.
fn resolve_media_token(token: &str, root: &Path) -> Option<PathBuf> {
    // Handle markdown links like `[plot](figures/plot.png)` or `[paper](file:///.../main.pdf)`
    if let Some(open) = token.find("](") {
        if let Some((_, p)) = resolve_markdown_target_close(token, open, root) {
            return Some(p);
        }
    }

    let cleaned = clean_media_path_slice(token)?;
    resolve_cleaned_media_slice(cleaned, root)
}

/// Extract existing media file paths and their canonicalized paths referenced
/// in terminal output, returning them in reverse order (most recently mentioned
/// first), deduplicated by canonical path.
fn extract_media_paths_with_canon(text: &str, root: &Path) -> Vec<(PathBuf, PathBuf)> {
    if !line_might_contain_media(text) {
        return Vec::new();
    }
    let mut found = Vec::new();
    let mut seen: HashSet<PathBuf> = HashSet::new();
    for token in text
        .split(is_media_token_sep)
        .filter(|s| !s.is_empty())
        .rev()
    {
        if !line_might_contain_media(token) {
            continue;
        }
        if let Some(resolved) = resolve_media_token(token, root) {
            let canon = std::fs::canonicalize(&resolved).unwrap_or_else(|_| resolved.clone());
            if seen.insert(canon.clone()) {
                found.push((resolved, canon));
            }
        }
    }
    found
}

fn is_media_token_sep(c: char) -> bool {
    c.is_whitespace()
        || matches!(
            c,
            '，' | '。'
                | '；'
                | '：'
                | '、'
                | '（'
                | '）'
                | '【'
                | '】'
                | '《'
                | '》'
                | '「'
                | '」'
        )
}

/// If the character cell at display column `col` on `line` falls inside a
/// media file path (relative, absolute, `~/...`, `file://...`, or markdown
/// link), return the resolved existing file path.
pub(crate) fn extract_media_path_at_col(line: &str, col: usize, root: &Path) -> Option<PathBuf> {
    use unicode_width::UnicodeWidthChar;

    // Zero-allocation fast-path: skip lines without any `.ext` media extension.
    if !line_might_contain_media(line) {
        return None;
    }

    // Walk whitespace- or CJK-punctuation-separated tokens tracking exact display column spans.
    let mut cur_col = 0usize;
    let mut tok_start_byte: Option<usize> = None;
    let mut tok_start_col = 0usize;

    for (byte_idx, ch) in line.char_indices() {
        let w = ch.width().unwrap_or(0);
        if is_media_token_sep(ch) {
            if let Some(start_b) = tok_start_byte.take() {
                if col >= tok_start_col && col < cur_col {
                    let raw = &line[start_b..byte_idx];
                    if line_might_contain_media(raw) {
                        return resolve_media_token(raw, root);
                    }
                    return None;
                }
            }
            if cur_col > col {
                return None;
            }
        } else if tok_start_byte.is_none() {
            if cur_col > col {
                return None;
            }
            tok_start_byte = Some(byte_idx);
            tok_start_col = cur_col;
        }
        cur_col = cur_col.saturating_add(w);
    }
    if let Some(start_b) = tok_start_byte {
        if col >= tok_start_col && col < cur_col {
            let raw = &line[start_b..];
            if line_might_contain_media(raw) {
                return resolve_media_token(raw, root);
            }
        }
    }
    None
}

/// Zero-allocation pre-check so lines with no media extensions skip
/// tokenization and filesystem `stat()` checks completely when highlighting
/// or click-testing media links.
fn line_might_contain_media(line: &str) -> bool {
    let bytes = line.as_bytes();
    let mut i = 0;
    while let Some(rel) = bytes[i..].iter().position(|&b| b == b'.') {
        let dot = i + rel;
        let rest = &bytes[dot + 1..];
        let ext_len = rest
            .iter()
            .take(5)
            .take_while(|b| b.is_ascii_alphanumeric())
            .count();
        if (3..=4).contains(&ext_len) {
            if let Ok(ext) = std::str::from_utf8(&rest[..ext_len]) {
                if MediaKind::from_ext(ext).is_some() {
                    return true;
                }
            }
        }
        i = dot + 1;
    }
    false
}

/// Check if a candidate token resolves to an existing media file, returning
/// `Some(md_close)` when it matched as a markdown `[label](target)` link
/// (carrying the resolved closing `)` byte offset) or `Some(None)` for a
/// plain/wrapped/file:// path. Avoids unnecessary `PathBuf` allocations for
/// absolute paths.
fn match_media_token_for_span(raw: &str, root: &Path) -> Option<Option<(usize, usize)>> {
    if let Some(open) = raw.find("](") {
        let after = open + 2;
        let first_close = raw[after..].find(')').map(|rel| after + rel);
        let last_close = raw.rfind(')');
        if let Some(close) = first_close {
            if after < close {
                if let Some(cleaned) = clean_media_path_slice(&raw[after..close]) {
                    if cleaned_media_slice_exists(cleaned, root) {
                        return Some(Some((open, close)));
                    }
                }
            }
        }
        if let Some(close) = last_close {
            if after < close && Some(close) != first_close {
                if let Some(cleaned) = clean_media_path_slice(&raw[after..close]) {
                    if cleaned_media_slice_exists(cleaned, root) {
                        return Some(Some((open, close)));
                    }
                }
            }
        }
    }

    let cleaned = clean_media_path_slice(raw)?;
    if cleaned_media_slice_exists(cleaned, root) {
        Some(None)
    } else {
        None
    }
}

/// Return display-column ranges `(start_col, end_col)` of every clickable media
/// file path on `line` that exists on disk relative to `root`.
pub(crate) fn extract_media_token_col_spans(line: &str, root: &Path) -> Vec<(usize, usize)> {
    use unicode_width::{UnicodeWidthChar, UnicodeWidthStr};

    if !line_might_contain_media(line) {
        return Vec::new();
    }

    let mut spans = Vec::new();
    let mut cur_col = 0usize;
    let mut tok_start_byte: Option<usize> = None;
    let mut tok_start_col = 0usize;

    let trim_span = |raw: &str,
                     start_col: usize,
                     end_col: usize,
                     md_match: Option<(usize, usize)>|
     -> (usize, usize) {
        // Markdown links:
        // - Complete single-token `[label](target)`: strip only outer wrappers
        //   around `[...](...)`, keeping the matching `[` and `)` underlined.
        // - Split multi-word label tail `word](target)`: underline just `target`
        //   so we don't highlight half a label.
        if let Some((open, target_close)) = md_match {
            let prefix = &raw[..open];
            let leading_stripped =
                prefix.trim_start_matches(|c: char| is_leading_wrapper(c) && c != '[');
            if leading_stripped.starts_with('[') {
                let lead_bytes = prefix.len() - leading_stripped.len();
                let s_col = start_col.saturating_add(raw[..lead_bytes].width());
                let e_col = start_col.saturating_add(raw[..=target_close].width());
                if s_col < e_col {
                    return (s_col, e_col);
                }
            } else {
                let inner = &raw[open + 2..target_close];
                let trimmed_end = inner.trim_end_matches(is_trailing_wrapper);
                let s_col = start_col.saturating_add(raw[..open + 2].width());
                let e_col = s_col.saturating_add(trimmed_end.width());
                if s_col < e_col {
                    return (s_col, e_col);
                }
            }
        }

        let mut s_col = start_col;
        let mut e_col = end_col;
        for ch in raw.chars() {
            if is_leading_wrapper(ch) {
                s_col = s_col.saturating_add(ch.width().unwrap_or(0));
            } else {
                break;
            }
        }
        for ch in raw.chars().rev() {
            if is_trailing_wrapper(ch) {
                e_col = e_col.saturating_sub(ch.width().unwrap_or(0));
            } else {
                break;
            }
        }
        if s_col < e_col {
            (s_col, e_col)
        } else {
            (start_col, end_col)
        }
    };

    for (byte_idx, ch) in line.char_indices() {
        let w = ch.width().unwrap_or(0);
        if is_media_token_sep(ch) {
            if let Some(start_b) = tok_start_byte.take() {
                let raw = &line[start_b..byte_idx];
                if line_might_contain_media(raw) {
                    if let Some(md_match) = match_media_token_for_span(raw, root) {
                        spans.push(trim_span(raw, tok_start_col, cur_col, md_match));
                    }
                }
            }
        } else if tok_start_byte.is_none() {
            tok_start_byte = Some(byte_idx);
            tok_start_col = cur_col;
        }
        cur_col = cur_col.saturating_add(w);
    }
    if let Some(start_b) = tok_start_byte {
        let raw = &line[start_b..];
        if line_might_contain_media(raw) {
            if let Some(md_match) = match_media_token_for_span(raw, root) {
                spans.push(trim_span(raw, tok_start_col, cur_col, md_match));
            }
        }
    }
    spans
}

fn build_entry_with_canon(
    path: &Path,
    canonical_path: PathBuf,
    root: &Path,
    from_chat: bool,
) -> Option<MediaEntry> {
    let kind = MediaKind::from_path(path)?;
    let meta = std::fs::metadata(path).ok()?;
    let modified_secs = meta
        .modified()
        .ok()
        .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
        .map(|d| d.as_secs())
        .unwrap_or(0);
    let display_path = path
        .strip_prefix(root)
        .map(|p| p.to_string_lossy().into_owned())
        .unwrap_or_else(|_| path.to_string_lossy().into_owned());
    Some(MediaEntry {
        path: path.to_path_buf(),
        canonical_path,
        display_path,
        kind,
        size_bytes: meta.len(),
        modified_secs,
        from_chat,
    })
}

/// Run an external media helper command while polling for cancellation and a
/// hard timeout, draining stdout and stderr concurrently so large PNG outputs
/// never deadlock pipe buffers and stale jobs kill & reap their child BEFORE
/// any `TempFileGuard` cleans up `$TMPDIR`.
fn run_command_cancellable(
    cmd: &mut Command,
    cancel: &CancelToken,
) -> Result<Output, CommandAbort> {
    if cancel.is_cancelled() {
        return Err(CommandAbort::Cancelled);
    }
    cmd.stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());

    let mut child = cmd.spawn().map_err(|_| CommandAbort::SpawnFailed)?;

    #[cfg(unix)]
    {
        use std::io::Read;
        use std::os::fd::AsFd;

        let started = Instant::now();
        let mut stdout = child.stdout.take();
        let mut stderr = child.stderr.take();
        let mut stdout_buf = Vec::new();
        let mut stderr_buf = Vec::new();
        let mut chunk = [0u8; 8192];

        while stdout.is_some() || stderr.is_some() {
            if cancel.is_cancelled() {
                let _ = child.kill();
                let _ = child.wait();
                return Err(CommandAbort::Cancelled);
            }
            if started.elapsed() >= SUBPROCESS_TIMEOUT {
                let _ = child.kill();
                let _ = child.wait();
                return Err(CommandAbort::TimedOut);
            }

            let mut pfds = Vec::with_capacity(2);
            let mut roles = [0u8; 2]; // 1 = stdout, 2 = stderr
            if let Some(ref out_pipe) = stdout {
                roles[pfds.len()] = 1;
                pfds.push(nix::poll::PollFd::new(
                    out_pipe.as_fd(),
                    nix::poll::PollFlags::POLLIN,
                ));
            }
            if let Some(ref err_pipe) = stderr {
                roles[pfds.len()] = 2;
                pfds.push(nix::poll::PollFd::new(
                    err_pipe.as_fd(),
                    nix::poll::PollFlags::POLLIN,
                ));
            }

            let poll_res = nix::poll::poll(&mut pfds, 25u16);
            let mut revents = [(0u8, nix::poll::PollFlags::empty()); 2];
            let poll_count = pfds.len();
            if matches!(poll_res, Ok(n) if n > 0) {
                for (idx, pfd) in pfds.iter().enumerate() {
                    revents[idx] = (
                        roles[idx],
                        pfd.revents().unwrap_or(nix::poll::PollFlags::empty()),
                    );
                }
            }
            drop(pfds);

            match poll_res {
                Ok(0) => continue,
                Err(nix::errno::Errno::EINTR) => continue,
                Err(_) => break,
                Ok(_) => {
                    for &(role, rev) in &revents[..poll_count] {
                        if rev.contains(nix::poll::PollFlags::POLLIN) {
                            if role == 1 {
                                if let Some(pipe) = stdout.as_mut() {
                                    match pipe.read(&mut chunk) {
                                        Ok(0) => stdout = None,
                                        Ok(n) => {
                                            if stdout_buf.len().saturating_add(n)
                                                > MAX_CAPTURE_STDOUT_BYTES
                                            {
                                                let _ = child.kill();
                                                let _ = child.wait();
                                                return Err(CommandAbort::TimedOut);
                                            }
                                            stdout_buf.extend_from_slice(&chunk[..n]);
                                        }
                                        Err(e) if e.kind() == std::io::ErrorKind::Interrupted => {}
                                        Err(_) => stdout = None,
                                    }
                                }
                            } else if let Some(pipe) = stderr.as_mut() {
                                match pipe.read(&mut chunk) {
                                    Ok(0) => stderr = None,
                                    Ok(n) => {
                                        let remaining = MAX_CAPTURE_STDERR_BYTES
                                            .saturating_sub(stderr_buf.len());
                                        if remaining > 0 {
                                            stderr_buf
                                                .extend_from_slice(&chunk[..n.min(remaining)]);
                                        }
                                    }
                                    Err(e) if e.kind() == std::io::ErrorKind::Interrupted => {}
                                    Err(_) => stderr = None,
                                }
                            }
                        } else if rev.intersects(
                            nix::poll::PollFlags::POLLHUP
                                | nix::poll::PollFlags::POLLERR
                                | nix::poll::PollFlags::POLLNVAL,
                        ) {
                            if role == 1 {
                                stdout = None;
                            } else {
                                stderr = None;
                            }
                        }
                    }
                }
            }
        }

        // Child may still be running after closing pipes or on poll error; wait
        // via bounded `try_wait` so cancel/timeout never wedges the worker.
        loop {
            if cancel.is_cancelled() {
                let _ = child.kill();
                let _ = child.wait();
                return Err(CommandAbort::Cancelled);
            }
            if started.elapsed() >= SUBPROCESS_TIMEOUT {
                let _ = child.kill();
                let _ = child.wait();
                return Err(CommandAbort::TimedOut);
            }
            match child.try_wait() {
                Ok(Some(status)) => {
                    return Ok(Output {
                        status,
                        stdout: stdout_buf,
                        stderr: stderr_buf,
                    });
                }
                Ok(None) => std::thread::sleep(Duration::from_millis(10)),
                Err(_) => {
                    let _ = child.kill();
                    let _ = child.wait();
                    return Err(CommandAbort::SpawnFailed);
                }
            }
        }
    }

    #[cfg(not(unix))]
    {
        let out = child
            .wait_with_output()
            .map_err(|_| CommandAbort::SpawnFailed)?;
        if cancel.is_cancelled() {
            return Err(CommandAbort::Cancelled);
        }
        Ok(out)
    }
}

fn render_key_to_frame(
    key: &RenderKey,
    known_meta: FileMeta,
    cancel: &CancelToken,
) -> RenderJobOutcome {
    if cancel.is_cancelled() {
        return RenderJobOutcome::Cancelled;
    }

    let rendered = match key {
        RenderKey::Image(path) => match render_image_png(path, cancel) {
            Ok(bytes) => Ok((bytes, None, None)),
            Err(None) => return RenderJobOutcome::Cancelled,
            Err(Some(err)) => Err(err),
        },
        RenderKey::Pdf { path, page } => {
            let pages = match known_meta.pdf_pages {
                Some(p) => Some(p),
                None => match probe_pdf_pages(path, cancel) {
                    Ok(p) => p,
                    Err(()) => return RenderJobOutcome::Cancelled,
                },
            };
            if cancel.is_cancelled() {
                return RenderJobOutcome::Cancelled;
            }
            let clamped = pages
                .map(|max| (*page).clamp(1, max.max(1)))
                .unwrap_or(*page);
            match render_pdf_page_png(path, clamped, cancel) {
                Ok(bytes) => Ok((bytes, pages, None)),
                Err(None) => return RenderJobOutcome::Cancelled,
                Err(Some(err)) => Err(err),
            }
        }
        RenderKey::VideoFrame { path, secs_tenths } => {
            let dur = match known_meta.video_duration_secs {
                Some(d) => Some(d),
                None => match probe_video_duration(path, cancel) {
                    Ok(d) => d,
                    Err(()) => return RenderJobOutcome::Cancelled,
                },
            };
            if cancel.is_cancelled() {
                return RenderJobOutcome::Cancelled;
            }
            let ts = f64::from(*secs_tenths) / 10.0;
            match render_video_frame_png(path, ts, cancel) {
                Ok(bytes) => Ok((bytes, None, dur)),
                Err(None) => return RenderJobOutcome::Cancelled,
                Err(Some(err)) => Err(err),
            }
        }
        RenderKey::VideoSheet(path) => {
            let dur = match known_meta.video_duration_secs {
                Some(d) => Some(d),
                None => match probe_video_duration(path, cancel) {
                    Ok(d) => d,
                    Err(()) => return RenderJobOutcome::Cancelled,
                },
            };
            if cancel.is_cancelled() {
                return RenderJobOutcome::Cancelled;
            }
            match render_video_contact_sheet_png(path, dur.unwrap_or(10.0), cancel) {
                Ok(bytes) => Ok((bytes, None, dur)),
                Err(None) => return RenderJobOutcome::Cancelled,
                Err(Some(err)) => Err(err),
            }
        }
    };

    let (png_bytes, pdf_pages, video_duration_secs) = match rendered {
        Ok(tuple) => tuple,
        Err(err) => return RenderJobOutcome::Done(Err(err)),
    };

    if cancel.is_cancelled() {
        return RenderJobOutcome::Cancelled;
    }

    let Some((width, height)) = parse_png_dimensions(&png_bytes) else {
        return RenderJobOutcome::Done(
            Err("Rendered output was not a valid PNG image".to_string()),
        );
    };
    let png_b64: Arc<str> = Arc::from(base64::engine::general_purpose::STANDARD.encode(&png_bytes));
    RenderJobOutcome::Done(Ok(RenderedFrame {
        graphic_key: 0,
        png_b64,
        width,
        height,
        pdf_pages,
        video_duration_secs,
    }))
}

fn render_image_png(path: &Path, cancel: &CancelToken) -> Result<Vec<u8>, Option<String>> {
    if cancel.is_cancelled() {
        return Err(None);
    }
    let ext = path.extension().and_then(|e| e.to_str()).unwrap_or("");

    if ext.eq_ignore_ascii_case("png") {
        use std::io::Read;
        let meta =
            std::fs::metadata(path).map_err(|e| Some(format!("Failed to stat image: {e}")))?;
        let file_len = meta.len();
        let mut header = [0u8; 24];
        let header_ok = std::fs::File::open(path)
            .and_then(|mut f| f.read_exact(&mut header))
            .is_ok();
        if cancel.is_cancelled() {
            return Err(None);
        }
        if header_ok {
            if let Some((w, h)) = parse_png_dimensions(&header) {
                if file_len <= DIRECT_PNG_MAX_BYTES as u64
                    && w <= DIRECT_PNG_MAX_WIDTH
                    && h <= DIRECT_PNG_MAX_HEIGHT
                {
                    let bytes = std::fs::read(path)
                        .map_err(|e| Some(format!("Failed to read image: {e}")))?;
                    return Ok(bytes);
                }
            }
        }
        // Downsample large PNGs before reading them into RAM; fall back to
        // reading the original only when bounded by `MAX_FALLBACK_PNG_BYTES`.
        match convert_raster_to_png(path, cancel) {
            Ok(resized) => return Ok(resized),
            Err(None) => return Err(None),
            Err(Some(_)) => {
                if file_len > MAX_FALLBACK_PNG_BYTES {
                    return Err(Some(format!(
                        "PNG ({}) is too large to display directly; install `magick` or `ffmpeg` to downsample.",
                        format_bytes(file_len)
                    )));
                }
                let bytes =
                    std::fs::read(path).map_err(|e| Some(format!("Failed to read image: {e}")))?;
                return Ok(bytes);
            }
        }
    }

    if ext.eq_ignore_ascii_case("svg") {
        let mut rsvg = Command::new("rsvg-convert");
        rsvg.args(["-w", "1200", "--keep-aspect-ratio"]).arg(path);
        match run_command_cancellable(&mut rsvg, cancel) {
            Ok(out) if out.status.success() && parse_png_dimensions(&out.stdout).is_some() => {
                return Ok(out.stdout);
            }
            Err(CommandAbort::Cancelled) => return Err(None),
            _ => {}
        }
        let mut magick = Command::new("magick");
        magick
            .args(["-background", "none"])
            .arg(path)
            .args(["-resize", "1200x1000>", "png:-"]);
        match run_command_cancellable(&mut magick, cancel) {
            Ok(out) if out.status.success() && parse_png_dimensions(&out.stdout).is_some() => {
                return Ok(out.stdout);
            }
            Err(CommandAbort::Cancelled) => return Err(None),
            _ => {}
        }
        return Err(Some(
            "SVG rendering requires `rsvg-convert` (librsvg) or `magick` (ImageMagick)."
                .to_string(),
        ));
    }

    convert_raster_to_png(path, cancel)
}

fn convert_raster_to_png(path: &Path, cancel: &CancelToken) -> Result<Vec<u8>, Option<String>> {
    let mut magick = Command::new("magick");
    magick
        .arg(format!("{}[0]", path.display()))
        .args(["-resize", "1400x1000>", "png:-"]);
    match run_command_cancellable(&mut magick, cancel) {
        Ok(out) if out.status.success() && parse_png_dimensions(&out.stdout).is_some() => {
            return Ok(out.stdout);
        }
        Err(CommandAbort::Cancelled) => return Err(None),
        _ => {}
    }

    let mut ffmpeg = Command::new("ffmpeg");
    ffmpeg.args(["-y", "-v", "error", "-i"]).arg(path).args([
        "-frames:v",
        "1",
        "-vf",
        "scale=min(1400\\,iw):min(1000\\,ih):force_original_aspect_ratio=decrease",
        "-f",
        "image2pipe",
        "-vcodec",
        "png",
        "-",
    ]);
    match run_command_cancellable(&mut ffmpeg, cancel) {
        Ok(out) if out.status.success() && parse_png_dimensions(&out.stdout).is_some() => {
            return Ok(out.stdout);
        }
        Err(CommandAbort::Cancelled) => return Err(None),
        _ => {}
    }

    #[cfg(target_os = "macos")]
    {
        if cancel.is_cancelled() {
            return Err(None);
        }
        let tmp = unique_temp_path("aoe-img", "png");
        let _guard = TempFileGuard(tmp.clone());
        let mut sips = Command::new("sips");
        sips.args(["-s", "format", "png", "-Z", "1400"])
            .arg(path)
            .arg("--out")
            .arg(&tmp);
        let ok = match run_command_cancellable(&mut sips, cancel) {
            Ok(o) => o.status.success(),
            Err(CommandAbort::Cancelled) => return Err(None),
            Err(_) => false,
        };
        let bytes = if ok { std::fs::read(&tmp).ok() } else { None };
        if let Some(b) = bytes.filter(|b| parse_png_dimensions(b).is_some()) {
            return Ok(b);
        }
    }

    Err(Some(
        "Image conversion requires `magick` (ImageMagick) or `ffmpeg` (or `sips` on macOS)."
            .to_string(),
    ))
}

fn probe_pdf_pages(path: &Path, cancel: &CancelToken) -> Result<Option<u32>, ()> {
    let mut cmd = Command::new("pdfinfo");
    cmd.arg(path);
    let out = match run_command_cancellable(&mut cmd, cancel) {
        Ok(o) => o,
        Err(CommandAbort::Cancelled) => return Err(()),
        Err(_) => return Ok(None),
    };
    if !out.status.success() {
        return Ok(None);
    }
    let text = String::from_utf8_lossy(&out.stdout);
    for line in text.lines() {
        if let Some(rest) = line.strip_prefix("Pages:") {
            if let Ok(n) = rest.trim().parse::<u32>() {
                return Ok(Some(n.max(1)));
            }
        }
    }
    Ok(None)
}

fn render_pdf_page_png(
    path: &Path,
    page: u32,
    cancel: &CancelToken,
) -> Result<Vec<u8>, Option<String>> {
    if cancel.is_cancelled() {
        return Err(None);
    }
    let prefix = unique_temp_path("aoe-pdf", "page");
    let png_path = PathBuf::from(format!("{}.png", prefix.display()));
    let _png_guard = TempFileGuard(png_path.clone());
    let _prefix_guard = TempFileGuard(prefix.clone());
    let page_str = page.to_string();
    let mut cmd = Command::new("pdftoppm");
    cmd.args([
        "-png",
        "-r",
        "150",
        "-f",
        &page_str,
        "-l",
        &page_str,
        "-singlefile",
    ])
    .arg(path)
    .arg(&prefix);
    match run_command_cancellable(&mut cmd, cancel) {
        Ok(o) if o.status.success() => std::fs::read(&png_path)
            .map_err(|e| Some(format!("Failed to read rendered PDF page: {e}"))),
        Ok(o) => {
            let stderr = String::from_utf8_lossy(&o.stderr).trim().to_string();
            Err(Some(if stderr.is_empty() {
                format!("pdftoppm exited with status {}", o.status)
            } else {
                stderr
            }))
        }
        Err(CommandAbort::Cancelled) => Err(None),
        Err(CommandAbort::TimedOut) => Err(Some("PDF page render timed out.".to_string())),
        Err(CommandAbort::SpawnFailed) => Err(Some(
            "PDF rendering requires `pdftoppm` (brew install poppler / sudo apt install poppler-utils)."
                .to_string(),
        )),
    }
}

fn probe_video_duration(path: &Path, cancel: &CancelToken) -> Result<Option<f64>, ()> {
    let mut cmd = Command::new("ffprobe");
    cmd.args([
        "-v",
        "error",
        "-show_entries",
        "format=duration",
        "-of",
        "default=noprint_wrappers=1:nokey=1",
    ])
    .arg(path);
    let out = match run_command_cancellable(&mut cmd, cancel) {
        Ok(o) => o,
        Err(CommandAbort::Cancelled) => return Err(()),
        Err(_) => return Ok(None),
    };
    if !out.status.success() {
        return Ok(None);
    }
    Ok(String::from_utf8_lossy(&out.stdout)
        .trim()
        .parse::<f64>()
        .ok()
        .filter(|d| d.is_finite() && *d > 0.0))
}

fn render_video_frame_png(
    path: &Path,
    timestamp_secs: f64,
    cancel: &CancelToken,
) -> Result<Vec<u8>, Option<String>> {
    let ts = format!("{:.2}", timestamp_secs.max(0.0));
    let mut cmd = Command::new("ffmpeg");
    cmd.args(["-y", "-v", "error", "-ss", &ts, "-i"])
        .arg(path)
        .args([
            "-frames:v",
            "1",
            "-vf",
            "scale=min(1280\\,iw):min(800\\,ih):force_original_aspect_ratio=decrease",
            "-f",
            "image2pipe",
            "-vcodec",
            "png",
            "-",
        ]);
    match run_command_cancellable(&mut cmd, cancel) {
        Ok(o) if o.status.success() && parse_png_dimensions(&o.stdout).is_some() => Ok(o.stdout),
        Ok(o) => {
            let stderr = String::from_utf8_lossy(&o.stderr).trim().to_string();
            Err(Some(if stderr.is_empty() {
                "ffmpeg did not produce a video frame at this timestamp.".to_string()
            } else {
                stderr
            }))
        }
        Err(CommandAbort::Cancelled) => Err(None),
        Err(CommandAbort::TimedOut) => Err(Some("Video frame render timed out.".to_string())),
        Err(CommandAbort::SpawnFailed) => Err(Some(
            "Video preview requires `ffmpeg` (brew install ffmpeg / sudo apt install ffmpeg)."
                .to_string(),
        )),
    }
}

/// Build a 3x3 contact sheet using 9 fast-seek inputs so even long videos
/// render in under a second over SSH.
fn render_video_contact_sheet_png(
    path: &Path,
    duration_secs: f64,
    cancel: &CancelToken,
) -> Result<Vec<u8>, Option<String>> {
    let dur = duration_secs.max(1.0);
    let mut cmd = Command::new("ffmpeg");
    cmd.args(["-y", "-v", "error"]);
    for i in 0..9 {
        let frac = (f64::from(i) + 0.5) / 9.0;
        let ts = format!("{:.2}", (dur * frac).min((dur - 0.1).max(0.0)));
        cmd.args(["-ss", &ts, "-i"]).arg(path);
    }
    let filter = "\
[0:v]scale=384:-2,setsar=1[v0];\
[1:v]scale=384:-2,setsar=1[v1];\
[2:v]scale=384:-2,setsar=1[v2];\
[3:v]scale=384:-2,setsar=1[v3];\
[4:v]scale=384:-2,setsar=1[v4];\
[5:v]scale=384:-2,setsar=1[v5];\
[6:v]scale=384:-2,setsar=1[v6];\
[7:v]scale=384:-2,setsar=1[v7];\
[8:v]scale=384:-2,setsar=1[v8];\
[v0][v1][v2]hstack=inputs=3[r0];\
[v3][v4][v5]hstack=inputs=3[r1];\
[v6][v7][v8]hstack=inputs=3[r2];\
[r0][r1][r2]vstack=inputs=3[out]";
    cmd.args([
        "-filter_complex",
        filter,
        "-map",
        "[out]",
        "-frames:v",
        "1",
        "-f",
        "image2pipe",
        "-vcodec",
        "png",
        "-",
    ]);
    match run_command_cancellable(&mut cmd, cancel) {
        Ok(o) if o.status.success() && parse_png_dimensions(&o.stdout).is_some() => Ok(o.stdout),
        Ok(_) => render_video_frame_png(path, dur * 0.1, cancel),
        Err(CommandAbort::Cancelled) => Err(None),
        Err(CommandAbort::TimedOut) => Err(Some("Video contact sheet timed out.".to_string())),
        Err(CommandAbort::SpawnFailed) => Err(Some(
            "Video contact sheets require `ffmpeg` (brew install ffmpeg / sudo apt install ffmpeg)."
                .to_string(),
        )),
    }
}

/// Parse `(width, height)` from a PNG's 24-byte header + IHDR chunk.
pub(crate) fn parse_png_dimensions(bytes: &[u8]) -> Option<(u32, u32)> {
    const SIG: [u8; 8] = [137, 80, 78, 71, 13, 10, 26, 10];
    if bytes.len() < 24 || bytes[0..8] != SIG || &bytes[12..16] != b"IHDR" {
        return None;
    }
    let w = u32::from_be_bytes([bytes[16], bytes[17], bytes[18], bytes[19]]);
    let h = u32::from_be_bytes([bytes[20], bytes[21], bytes[22], bytes[23]]);
    if w == 0 || h == 0 {
        return None;
    }
    Some((w, h))
}

/// Compute a centered `(x, y, cols, rows)` placement inside `pane` that preserves
/// the exact image aspect ratio given terminal cell pixel size `(cell_w, cell_h)`.
pub(crate) fn fit_image_rect(
    pane: Rect,
    img_w: u32,
    img_h: u32,
    cell_w_px: f64,
    cell_h_px: f64,
) -> (u16, u16, u16, u16) {
    if pane.width == 0 || pane.height == 0 {
        return (pane.x, pane.y, 0, 0);
    }
    if img_w == 0 || img_h == 0 {
        return (pane.x, pane.y, pane.width.max(1), pane.height.max(1));
    }
    let max_w_px = f64::from(pane.width) * cell_w_px;
    let max_h_px = f64::from(pane.height) * cell_h_px;
    let scale = (max_w_px / f64::from(img_w)).min(max_h_px / f64::from(img_h));
    let cols = ((f64::from(img_w) * scale) / cell_w_px)
        .round()
        .clamp(1.0, f64::from(pane.width)) as u16;
    let rows = ((f64::from(img_h) * scale) / cell_h_px)
        .round()
        .clamp(1.0, f64::from(pane.height)) as u16;
    let x = pane.x + (pane.width.saturating_sub(cols)) / 2;
    let y = pane.y + (pane.height.saturating_sub(rows)) / 2;
    (x, y, cols, rows)
}

fn unique_temp_path(prefix: &str, ext: &str) -> PathBuf {
    static COUNTER: AtomicU64 = AtomicU64::new(0);
    let n = COUNTER.fetch_add(1, Ordering::Relaxed);
    let ts = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    std::env::temp_dir().join(format!("{prefix}-{}-{ts}-{n}.{ext}", std::process::id()))
}

fn open_externally(path: &Path) {
    #[cfg(target_os = "macos")]
    let _ = Command::new("open").arg(path).spawn();
    #[cfg(target_os = "linux")]
    let _ = Command::new("xdg-open").arg(path).spawn();
}

fn rect_contains(r: Rect, col: u16, row: u16) -> bool {
    col >= r.x && col < r.right() && row >= r.y && row < r.bottom()
}

fn truncate_left(s: &str, max_width: usize) -> String {
    use unicode_width::{UnicodeWidthChar, UnicodeWidthStr};

    if max_width == 0 {
        return String::new();
    }
    if s.width() <= max_width {
        return s.to_string();
    }
    if max_width == 1 {
        return "…".to_string();
    }
    let budget = max_width - 1;
    let mut used = 0usize;
    let mut start_byte = s.len();
    for (idx, ch) in s.char_indices().rev() {
        let w = ch.width().unwrap_or(0);
        if used + w > budget {
            break;
        }
        used += w;
        start_byte = idx;
    }
    format!("…{}", &s[start_byte..])
}

fn format_bytes(bytes: u64) -> String {
    if bytes < 1024 {
        format!("{bytes} B")
    } else if bytes < 1024 * 1024 {
        format!("{:.1} KB", bytes as f64 / 1024.0)
    } else {
        format!("{:.1} MB", bytes as f64 / (1024.0 * 1024.0))
    }
}

fn format_timestamp(secs: f64) -> String {
    let total = secs.max(0.0).floor() as u64;
    let h = total / 3600;
    let m = (total % 3600) / 60;
    let s = total % 60;
    if h > 0 {
        format!("{h:02}:{m:02}:{s:02}")
    } else {
        format!("{m:02}:{s:02}")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_png_dimensions_reads_valid_ihdr_and_rejects_garbage() {
        let mut png = vec![137, 80, 78, 71, 13, 10, 26, 10, 0, 0, 0, 13];
        png.extend_from_slice(b"IHDR");
        png.extend_from_slice(&640u32.to_be_bytes());
        png.extend_from_slice(&480u32.to_be_bytes());
        assert_eq!(parse_png_dimensions(&png), Some((640, 480)));
        assert_eq!(parse_png_dimensions(b"not a png"), None);
    }

    #[test]
    fn fit_image_rect_preserves_aspect_ratio_and_centers() {
        let pane = Rect::new(40, 2, 80, 24);
        // 1:1 square image in 10x20 px cells -> 24 rows = 480px tall -> 48 cols wide.
        let (x, y, cols, rows) = fit_image_rect(pane, 1000, 1000, 10.0, 20.0);
        assert_eq!((cols, rows), (48, 24));
        assert_eq!((x, y), (40 + 16, 2));

        // Wide 2:1 image -> fills full 80 cols (800px wide) -> 400px tall = 20 rows.
        let (x2, y2, cols2, rows2) = fit_image_rect(pane, 1600, 800, 10.0, 20.0);
        assert_eq!((cols2, rows2), (80, 20));
        assert_eq!((x2, y2), (40, 4));
    }

    #[test]
    fn discover_media_files_pins_chat_mentions_first_and_skips_git() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path();
        std::fs::create_dir_all(root.join("figs")).unwrap();
        std::fs::create_dir_all(root.join(".git")).unwrap();
        std::fs::write(root.join("figs/loss.png"), b"fake").unwrap();
        std::fs::write(root.join("paper.pdf"), b"fake").unwrap();
        std::fs::write(root.join("demo.mp4"), b"fake").unwrap();
        std::fs::write(root.join(".git/ignored.png"), b"fake").unwrap();
        std::fs::write(root.join("notes.txt"), b"fake").unwrap();

        let chat = "Saved training plot to `figs/loss.png` and compiled paper.pdf.";
        let entries = discover_media_files(root, chat);
        assert_eq!(entries.len(), 3);
        // Most recently mentioned in chat (`paper.pdf`) comes first, then `figs/loss.png`.
        assert_eq!(entries[0].display_path, "paper.pdf");
        assert!(entries[0].from_chat);
        assert_eq!(entries[1].display_path, "figs/loss.png");
        assert!(entries[1].from_chat);
        assert_eq!(entries[2].display_path, "demo.mp4");
        assert!(!entries[2].from_chat);
    }

    #[test]
    fn extract_media_path_at_col_handles_relative_file_url_and_markdown_links() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path();
        std::fs::create_dir_all(root.join("figs")).unwrap();
        let plot = root.join("figs/loss.png");
        let pdf = root.join("paper.pdf");
        std::fs::write(&plot, b"fake").unwrap();
        std::fs::write(&pdf, b"fake").unwrap();

        let line = format!(
            "Look at `figs/loss.png` or [paper](file://{}) now",
            pdf.display()
        );
        // Click on `figs/loss.png` (starts at col 8)
        assert_eq!(extract_media_path_at_col(&line, 12, root), Some(plot));
        // Click on `[paper](file://...)`
        let md_col = line.find("[paper]").unwrap() + 2;
        assert_eq!(extract_media_path_at_col(&line, md_col, root), Some(pdf));
        // Click on plain text ("Look") returns None
        assert_eq!(extract_media_path_at_col(&line, 1, root), None);
    }

    #[test]
    fn docked_mouse_ignores_clicks_outside_panel_and_toggles_layout() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path();
        let pdf = root.join("paper.pdf");
        std::fs::write(&pdf, b"fake").unwrap();

        let mut view = MediaPreviewView::new(
            "sess-1".to_string(),
            root.to_path_buf(),
            "test".to_string(),
            String::new(),
            Some(pdf.clone()),
            MediaPreviewLayout::Docked,
            false,
            Arc::new(Notify::new()),
        );
        assert!(view.is_docked());
        assert_eq!(view.selected_path(), Some(pdf.as_path()));

        // Simulate docked area on the right half (x=60..120, y=0..30).
        view.outer_area = Rect::new(60, 0, 60, 30);
        let outside_click = MouseEvent {
            kind: MouseEventKind::Down(crossterm::event::MouseButton::Left),
            column: 20,
            row: 10,
            modifiers: KeyModifiers::NONE,
        };
        assert_eq!(
            view.handle_mouse(outside_click),
            MediaPreviewMouseResult::Ignored
        );

        view.toggle_layout();
        assert!(view.is_full());
        // In Full mode, clicks anywhere are consumed.
        assert_eq!(
            view.handle_mouse(outside_click),
            MediaPreviewMouseResult::Consumed
        );
    }

    #[test]
    fn media_preview_renders_rounded_borders_toolbar_and_gato_ssh_hint() {
        use ratatui::backend::TestBackend;
        use ratatui::Terminal;

        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path();
        let img = root.join("plot.png");
        std::fs::write(&img, b"fake").unwrap();

        let mut view = MediaPreviewView::new(
            "sess-1".to_string(),
            root.to_path_buf(),
            "kanagawa-test".to_string(),
            "Saved `plot.png`".to_string(),
            Some(img.clone()),
            MediaPreviewLayout::Full,
            false,
            Arc::new(Notify::new()),
        );
        // Seed a cached frame so the non-Kitty fallback hint renders deterministically.
        view.insert_cache(
            RenderKey::Image(img),
            RenderedFrame {
                graphic_key: 1,
                png_b64: Arc::from("iVBORw0KGgo="),
                width: 800,
                height: 600,
                pdf_pages: None,
                video_duration_secs: None,
            },
        );
        view.loading_key = None;

        let theme = crate::tui::styles::load_theme("kanagawa-wave");
        let backend = TestBackend::new(110, 26);
        let mut terminal = Terminal::new(backend).unwrap();
        terminal.draw(|f| view.render(f, f.area(), &theme)).unwrap();

        let buf = terminal.backend().buffer();
        let mut rendered = String::new();
        for y in 0..buf.area.height {
            for x in 0..buf.area.width {
                rendered.push_str(buf[(x, y)].symbol());
            }
            rendered.push('\n');
        }
        // Sleek rounded borders (no Thick heavy corners).
        assert!(rendered.contains('╭'));
        assert!(rendered.contains('╰'));
        assert!(!rendered.contains('┏'));
        // Toolbar controls & chat star highlight.
        assert!(rendered.contains("★"));
        assert!(rendered.contains("◫ Split"));
        assert!(rendered.contains("GATO_KITTY_ICONS=1"));
        assert!(!rendered.contains("ARMADA_KITTY_ICONS=1"));
    }

    #[test]
    fn extract_media_token_col_spans_highlights_only_existing_paths() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path();
        std::fs::create_dir_all(root.join("figs")).unwrap();
        std::fs::write(root.join("figs/loss.png"), b"png").unwrap();

        let line = "  • `figs/loss.png` and missing.png done";
        let spans = extract_media_token_col_spans(line, root);
        assert_eq!(spans.len(), 1);
        let (s, e) = spans[0];
        let chars: Vec<char> = line.chars().collect();
        let slice: String = chars[s..e].iter().collect();
        assert_eq!(slice, "figs/loss.png");
    }

    #[test]
    fn docked_slide_animation_opens_and_closes_cleanly() {
        let tmp = tempfile::tempdir().unwrap();
        let mut view = MediaPreviewView::new(
            "sess-anim".to_string(),
            tmp.path().to_path_buf(),
            "anim".to_string(),
            String::new(),
            None,
            MediaPreviewLayout::Docked,
            false,
            Arc::new(Notify::new()),
        );
        assert!(view.is_animating());
        assert!(!view.is_close_finished());
        // Docked close begins slide-out rather than immediate drop.
        assert!(!view.begin_close());
        view.cancel_close();
        assert!(!view.slide_closing);
        // Full mode closes immediately.
        view.set_layout(MediaPreviewLayout::Full);
        assert!(view.begin_close());
    }

    #[test]
    fn begin_close_immediately_clears_graphic_and_ignores_mouse_during_slide_out() {
        use ratatui::backend::TestBackend;
        use ratatui::Terminal;

        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path();
        let img = root.join("plot.png");
        std::fs::write(&img, b"fake").unwrap();

        let mut view = MediaPreviewView::new(
            "sess-close".to_string(),
            root.to_path_buf(),
            "close-test".to_string(),
            String::new(),
            Some(img.clone()),
            MediaPreviewLayout::Docked,
            true,
            Arc::new(Notify::new()),
        );
        view.insert_cache(
            RenderKey::Image(img),
            RenderedFrame {
                graphic_key: 7,
                png_b64: Arc::from("iVBORw0KGgo="),
                width: 800,
                height: 600,
                pdf_pages: None,
                video_duration_secs: None,
            },
        );
        view.loading_key = None;
        // Fast-forward past open duration: `is_animating()` must STAY true
        // until `render_docked()` paints the final settled frame (`progress == 1.0`)
        // and places the Kitty graphic, then immediately flip false.
        view.slide_started = Instant::now() - SLIDE_OPEN_DURATION - Duration::from_millis(20);
        assert!(
            view.is_animating(),
            "is_animating must remain true past SLIDE_OPEN_DURATION until settled frame renders"
        );

        let theme = crate::tui::styles::load_theme("kanagawa-wave");
        let backend = TestBackend::new(80, 24);
        let mut terminal = Terminal::new(backend).unwrap();
        terminal
            .draw(|f| view.render_docked(f, Rect::new(20, 0, 60, 24), &theme))
            .unwrap();
        assert!(
            !view.is_animating(),
            "is_animating must flip false once render_docked paints the settled frame"
        );
        assert!(
            view.current_graphic().is_some(),
            "settled docked split should expose current_graphic"
        );

        // Beginning close must clear current_graphic immediately before any
        // subsequent render, so Kitty graphics disappear on frame 0 of slide-out.
        assert!(!view.begin_close());
        assert!(
            view.current_graphic().is_none(),
            "begin_close must immediately clear current_graphic"
        );

        // Rendering a slide-out frame right after begin_close (progress ~ 1.0)
        // must NOT re-populate current_graphic (prevents ghost Kitty overlays).
        terminal
            .draw(|f| view.render_docked(f, Rect::new(22, 0, 58, 24), &theme))
            .unwrap();
        assert!(
            view.current_graphic().is_none(),
            "closing docked split must never emit a Kitty graphic"
        );

        // Mouse clicks and scrolls inside the receding panel are ignored so
        // clicks reach the chat underneath.
        let click_inside = MouseEvent {
            kind: MouseEventKind::Down(crossterm::event::MouseButton::Left),
            column: 35,
            row: 10,
            modifiers: KeyModifiers::NONE,
        };
        assert_eq!(
            view.handle_mouse(click_inside),
            MediaPreviewMouseResult::Ignored
        );
    }

    #[test]
    fn docked_slide_progress_is_monotonic_for_open_and_close() {
        // Pure cubic ease-out endpoints and strict monotonicity.
        assert_eq!(ease_out_cubic(0.0), 0.0);
        assert_eq!(ease_out_cubic(1.0), 1.0);
        let mut prev = 0.0f32;
        for step in 1..=20 {
            let t = step as f32 / 20.0;
            let v = ease_out_cubic(t);
            assert!(v > prev, "ease_out_cubic must be strictly increasing");
            prev = v;
        }

        let tmp = tempfile::tempdir().unwrap();
        let mut view = MediaPreviewView::new(
            "sess-mono".to_string(),
            tmp.path().to_path_buf(),
            "mono".to_string(),
            String::new(),
            None,
            MediaPreviewLayout::Docked,
            false,
            Arc::new(Notify::new()),
        );

        // Slide open: monotonic 0.0 -> 1.0 across SLIDE_OPEN_DURATION.
        let mut last_open = view.docked_slide_progress_at(Duration::ZERO);
        assert_eq!(last_open, 0.0);
        for ms in (16..=SLIDE_OPEN_DURATION.as_millis() as u64).step_by(16) {
            let p = view.docked_slide_progress_at(Duration::from_millis(ms));
            assert!(
                p >= last_open,
                "open progress regressed at {ms}ms: {p} < {last_open}"
            );
            last_open = p;
        }
        assert_eq!(view.docked_slide_progress_at(SLIDE_OPEN_DURATION), 1.0);

        // Simulate settled open -> begin_close -> monotonic 1.0 -> 0.0.
        view.slide_started = Instant::now() - SLIDE_OPEN_DURATION - Duration::from_millis(10);
        assert!(!view.begin_close());
        let mut last_close = view.docked_slide_progress_at(Duration::ZERO);
        assert!((last_close - 1.0).abs() < 1e-5);
        for ms in (16..=SLIDE_CLOSE_DURATION.as_millis() as u64).step_by(16) {
            let p = view.docked_slide_progress_at(Duration::from_millis(ms));
            assert!(
                p <= last_close,
                "close progress increased at {ms}ms: {p} > {last_close}"
            );
            last_close = p;
        }
        assert_eq!(view.docked_slide_progress_at(SLIDE_CLOSE_DURATION), 0.0);
        assert!(
            SLIDE_CLOSE_DURATION <= Duration::from_millis(100),
            "slide close must stay snappy (<= 100ms)"
        );
        view.slide_started = Instant::now() - SLIDE_CLOSE_DURATION;
        assert!(view.is_close_finished());
        assert!(!view.is_animating());
    }

    #[test]
    fn extract_media_token_col_spans_handles_edge_cases_and_wide_unicode() {
        use unicode_width::UnicodeWidthChar;

        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path();
        std::fs::create_dir_all(root.join("figs")).unwrap();
        let plot = root.join("figs/loss.png");
        let pdf = root.join("paper.pdf");
        let wide_img = root.join("图表.png");
        std::fs::write(&plot, b"png").unwrap();
        std::fs::write(&pdf, b"pdf").unwrap();
        std::fs::write(&wide_img, b"png").unwrap();

        let slice_by_cols = |line: &str, start_col: usize, end_col: usize| -> String {
            let mut out = String::new();
            let mut col = 0usize;
            for ch in line.chars() {
                let w = ch.width().unwrap_or(0);
                if col >= start_col && col < end_col {
                    out.push(ch);
                }
                col += w;
            }
            out
        };

        // 1. Lines without media extensions short-circuit cleanly.
        assert!(!line_might_contain_media("plain text without dot"));
        assert!(!line_might_contain_media("src/main.rs:42 version 1.2.3"));
        assert!(extract_media_token_col_spans("src/main.rs:42 version 1.2.3", root).is_empty());

        // 2. Trailing punctuation and wrappers.
        let line_punct = "Saved (figs/loss.png), paper.pdf! And `figs/loss.png`.";
        let spans_punct = extract_media_token_col_spans(line_punct, root);
        assert_eq!(spans_punct.len(), 3);
        assert_eq!(
            slice_by_cols(line_punct, spans_punct[0].0, spans_punct[0].1),
            "figs/loss.png"
        );
        assert_eq!(
            slice_by_cols(line_punct, spans_punct[1].0, spans_punct[1].1),
            "paper.pdf"
        );
        assert_eq!(
            slice_by_cols(line_punct, spans_punct[2].0, spans_punct[2].1),
            "figs/loss.png"
        );

        // 3. Markdown links: single-word label keeps [label](target) intact;
        //    multi-word label highlights the target path cleanly.
        let line_md = format!(
            "See [plot](figs/loss.png). Also [full paper](file://{}).",
            pdf.display()
        );
        let spans_md = extract_media_token_col_spans(&line_md, root);
        assert_eq!(spans_md.len(), 2);
        assert_eq!(
            slice_by_cols(&line_md, spans_md[0].0, spans_md[0].1),
            "[plot](figs/loss.png)"
        );
        assert_eq!(
            slice_by_cols(&line_md, spans_md[1].0, spans_md[1].1),
            format!("file://{}", pdf.display())
        );

        // 4. Wide unicode chars (CJK + emoji before and inside filename).
        let line_wide = "看图 📊 （图表.png），done";
        let spans_wide = extract_media_token_col_spans(line_wide, root);
        assert_eq!(spans_wide.len(), 1);
        assert_eq!(
            slice_by_cols(line_wide, spans_wide[0].0, spans_wide[0].1),
            "图表.png"
        );
        assert_eq!(
            extract_media_path_at_col(line_wide, spans_wide[0].0, root),
            Some(wide_img)
        );

        // 5. `~/...` path when HOME resolves to an existing file.
        if let Some(home) = std::env::var_os("HOME") {
            let home_tmp = tempfile::Builder::new()
                .prefix("gato-media-span-test-")
                .suffix(".png")
                .tempfile_in(&home);
            if let Ok(file) = home_tmp {
                if let Some(name) = file.path().file_name().and_then(|n| n.to_str()) {
                    let tilde_token = format!("~/{name}");
                    let line_tilde = format!("Check {tilde_token}!");
                    let spans_tilde = extract_media_token_col_spans(&line_tilde, root);
                    assert_eq!(spans_tilde.len(), 1);
                    assert_eq!(
                        slice_by_cols(&line_tilde, spans_tilde[0].0, spans_tilde[0].1),
                        tilde_token
                    );
                }
            }
        }
    }

    #[test]
    fn stale_worker_generation_is_discarded_after_cache_hit_switch() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path();
        let a = root.join("a.png");
        let b = root.join("b.png");
        std::fs::write(&a, b"fake").unwrap();
        std::fs::write(&b, b"fake").unwrap();

        let mut view = MediaPreviewView::new(
            "sess-gen".to_string(),
            root.to_path_buf(),
            "gen".to_string(),
            String::new(),
            Some(a.clone()),
            MediaPreviewLayout::Docked,
            false,
            Arc::new(Notify::new()),
        );
        // Seed `b` in the cache and simulate an in-flight render for `a`.
        let key_a = RenderKey::Image(a);
        let key_b = RenderKey::Image(b.clone());
        view.insert_cache(
            key_b.clone(),
            RenderedFrame {
                graphic_key: 1,
                png_b64: Arc::from("iVBORw0KGgo="),
                width: 100,
                height: 100,
                pdf_pages: None,
                video_duration_secs: None,
            },
        );
        let stale_gen = view.generation.load(Ordering::Relaxed);
        view.loading_key = Some(key_a.clone());

        // Switching to already-cached `b` bumps generation so `a`'s late error
        // cannot pollute `last_error` on `b`.
        view.scan_rx = None;
        view.focus_path(&b);
        assert!(view.loading_key.is_none());
        view.result_tx
            .send(RenderResult {
                generation: stale_gen,
                key: key_a,
                outcome: Err("stale worker error".to_string()),
            })
            .unwrap();
        assert!(!view.poll());
        assert!(view.last_error.is_none());
    }

    #[test]
    fn render_docked_narrow_widths_never_panic() {
        use ratatui::backend::TestBackend;
        use ratatui::Terminal;

        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path();
        let img = root.join("plot.png");
        std::fs::write(&img, b"fake").unwrap();

        let mut view = MediaPreviewView::new(
            "sess-narrow".to_string(),
            root.to_path_buf(),
            "narrow".to_string(),
            String::new(),
            Some(img),
            MediaPreviewLayout::Docked,
            true,
            Arc::new(Notify::new()),
        );
        let theme = crate::tui::styles::load_theme("kanagawa-wave");
        let backend = TestBackend::new(40, 20);
        let mut terminal = Terminal::new(backend).unwrap();
        for w in 0..=12u16 {
            for h in 0..=6u16 {
                terminal
                    .draw(|f| view.render_docked(f, Rect::new(0, 0, w, h), &theme))
                    .unwrap();
            }
        }
    }

    #[test]
    fn extract_media_handles_parentheses_trailing_parens_and_cjk_separators() {
        use unicode_width::UnicodeWidthChar;

        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path();
        std::fs::create_dir_all(root.join("figs")).unwrap();
        let plain = root.join("figs/loss.png");
        let paren = root.join("figs/plot(1).png");
        std::fs::write(&plain, b"png").unwrap();
        std::fs::write(&paren, b"png").unwrap();

        let slice_by_cols = |line: &str, start_col: usize, end_col: usize| -> String {
            let mut out = String::new();
            let mut col = 0usize;
            for ch in line.chars() {
                let w = ch.width().unwrap_or(0);
                if col >= start_col && col < end_col {
                    out.push(ch);
                }
                col += w;
            }
            out
        };

        // Markdown link followed immediately by parenthesized note `[plot](figs/loss.png)(v2)`.
        let line_md_note = "See [plot](figs/loss.png)(v2) and [alt](figs/plot(1).png).";
        let spans = extract_media_token_col_spans(line_md_note, root);
        assert_eq!(spans.len(), 2);
        assert_eq!(
            slice_by_cols(line_md_note, spans[0].0, spans[0].1),
            "[plot](figs/loss.png)"
        );
        assert_eq!(
            slice_by_cols(line_md_note, spans[1].0, spans[1].1),
            "[alt](figs/plot(1).png)"
        );
        assert_eq!(
            extract_media_path_at_col(line_md_note, spans[0].0 + 1, root),
            Some(plain.clone())
        );
        assert_eq!(
            extract_media_path_at_col(line_md_note, spans[1].0 + 1, root),
            Some(paren.clone())
        );

        // CJK-separated mentions are discovered in `extract_media_paths_with_canon` too
        // (most recently mentioned first).
        let cjk = "看图：figs/loss.png，还有：figs/plot(1).png。";
        let found: Vec<PathBuf> = extract_media_paths_with_canon(cjk, root)
            .into_iter()
            .map(|(p, _)| p)
            .collect();
        assert_eq!(found, vec![paren, plain]);

        // Plain lines without extensions return None immediately.
        assert_eq!(
            extract_media_path_at_col("no extensions here at all", 5, root),
            None
        );
    }

    #[test]
    fn occluded_docked_slide_stops_animating_after_settle_grace() {
        let tmp = tempfile::tempdir().unwrap();
        let mut view = MediaPreviewView::new(
            "sess-occluded".to_string(),
            tmp.path().to_path_buf(),
            "occluded".to_string(),
            String::new(),
            None,
            MediaPreviewLayout::Docked,
            false,
            Arc::new(Notify::new()),
        );
        // Past open duration + grace without `render_docked()` ever running:
        // must stop reporting `is_animating()` so an occluded panel never spins
        // the event loop at 60fps indefinitely.
        view.slide_started = Instant::now()
            - SLIDE_OPEN_DURATION
            - SLIDE_OPEN_SETTLE_GRACE
            - Duration::from_millis(5);
        assert!(!view.is_animating());
    }

    #[test]
    fn worker_conflates_rapid_jobs_and_skips_stale_generations() {
        // Submitting multiple rapid jobs while generation advances must only
        // retain the latest job in the single bounded pending slot and skip
        // stale generations without spawning subprocesses.
        let generation = Arc::new(AtomicU64::new(1));
        let (tx, _rx) = mpsc::channel();
        let wake = Arc::new(Notify::new());
        let worker = RenderWorker::new(Arc::clone(&generation), tx, wake);

        // Put two jobs directly into the shared mailbox without starting the
        // thread yet: second job must overwrite the first (bounded queue of 1).
        {
            let mut slot = worker.shared.pending.lock().unwrap();
            *slot = Some(PendingRenderJob {
                generation: 1,
                key: RenderKey::Pdf {
                    path: PathBuf::from("/nonexistent/a.pdf"),
                    page: 1,
                },
                known_meta: FileMeta::default(),
            });
            *slot = Some(PendingRenderJob {
                generation: 2,
                key: RenderKey::Pdf {
                    path: PathBuf::from("/nonexistent/a.pdf"),
                    page: 2,
                },
                known_meta: FileMeta::default(),
            });
            assert_eq!(slot.as_ref().map(|j| j.generation), Some(2));
        }

        // A stale CancelToken immediately short-circuits `render_key_to_frame`
        // BEFORE invoking any external tool (`ffmpeg`/`pdftoppm`).
        generation.store(5, Ordering::Release);
        let stale_cancel = CancelToken {
            generation: Arc::clone(&generation),
            expected_gen: 2,
            closed: Arc::clone(&worker.shared.closed),
        };
        let outcome = render_key_to_frame(
            &RenderKey::Pdf {
                path: PathBuf::from("/nonexistent/a.pdf"),
                page: 2,
            },
            FileMeta::default(),
            &stale_cancel,
        );
        assert!(matches!(outcome, RenderJobOutcome::Cancelled));

        #[cfg(unix)]
        {
            // An already-running subprocess is killed promptly when the
            // generation advances (proving rapid scrubbing cancels stale jobs).
            let gen_live = Arc::new(AtomicU64::new(1));
            let closed_live = Arc::new(AtomicBool::new(false));
            let cancel_live = CancelToken {
                generation: Arc::clone(&gen_live),
                expected_gen: 1,
                closed: Arc::clone(&closed_live),
            };
            let gen_bumper = Arc::clone(&gen_live);
            let bumper = std::thread::spawn(move || {
                std::thread::sleep(Duration::from_millis(40));
                gen_bumper.store(2, Ordering::Release);
            });
            let started = Instant::now();
            let mut sleep_cmd = Command::new("sleep");
            sleep_cmd.arg("5");
            let res = run_command_cancellable(&mut sleep_cmd, &cancel_live);
            bumper.join().unwrap();
            assert!(matches!(res, Err(CommandAbort::Cancelled)));
            assert!(
                started.elapsed() < Duration::from_secs(1),
                "cancelled subprocess should abort promptly, took {:?}",
                started.elapsed()
            );
        }

        worker.shutdown();
    }

    #[test]
    fn render_full_handles_zero_and_tiny_areas_and_fit_image_rect_zero_pane() {
        use ratatui::backend::TestBackend;
        use ratatui::Terminal;

        assert_eq!(
            fit_image_rect(Rect::new(5, 7, 0, 0), 800, 600, 10.0, 20.0),
            (5, 7, 0, 0)
        );
        assert_eq!(
            fit_image_rect(Rect::new(5, 7, 0, 10), 800, 600, 10.0, 20.0),
            (5, 7, 0, 0)
        );

        // CJK display-width truncation must never exceed max_width.
        use unicode_width::UnicodeWidthStr;
        let truncated = truncate_left("目录/图表测试.png", 8);
        assert!(truncated.starts_with('…'));
        assert!(
            truncated.width() <= 8,
            "got `{truncated}` width {}",
            truncated.width()
        );

        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path();
        let img = root.join("plot.png");
        std::fs::write(&img, b"fake").unwrap();

        let mut view = MediaPreviewView::new(
            "sess-tiny".to_string(),
            root.to_path_buf(),
            "tiny".to_string(),
            String::new(),
            Some(img),
            MediaPreviewLayout::Full,
            true,
            Arc::new(Notify::new()),
        );
        let theme = crate::tui::styles::load_theme("kanagawa-wave");
        for (w, h) in [(0, 0), (1, 1), (40, 0), (0, 10), (4, 3)] {
            let mut terminal = Terminal::new(TestBackend::new(w, h)).unwrap();
            terminal.draw(|f| view.render(f, f.area(), &theme)).unwrap();
        }
    }

    #[test]
    fn refresh_when_entries_shrink_below_selected_does_not_panic() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path();
        let p1 = root.join("a.png");
        let p2 = root.join("b.png");
        let p3 = root.join("c.png");
        std::fs::write(&p1, b"png").unwrap();
        std::fs::write(&p2, b"png").unwrap();
        std::fs::write(&p3, b"png").unwrap();

        let mut view = MediaPreviewView::new(
            "sess-shrink".to_string(),
            root.to_path_buf(),
            "shrink".to_string(),
            String::new(),
            None,
            MediaPreviewLayout::Full,
            false,
            Arc::new(Notify::new()),
        );
        view.scan_rx = None;
        let initial = discover_media_files(root, "");
        view.apply_discovered_entries(initial, None);
        assert_eq!(view.entries.len(), 3);
        view.selected = 2; // last entry

        // Shrink workspace to 1 file and apply the refreshed entry list.
        std::fs::remove_file(&p2).unwrap();
        std::fs::remove_file(&p3).unwrap();
        let shrunk = discover_media_files(root, "");
        assert_eq!(shrunk.len(), 1);
        view.apply_discovered_entries(shrunk, None);
        assert_eq!(view.filtered_indices.len(), 1);
        assert_eq!(view.selected, 0);
        assert_eq!(view.selected_path(), Some(p1.as_path()));
    }
}
