//! Persistent detached PTY multiplexer daemon (`gato __muxd`).
//!
//! Owns all managed PTYs, their child process groups, and their authoritative
//! [`VtBackend`] terminal emulators. Serves concurrent clients over a single
//! `0600` Unix domain socket:
//!
//! - One-shot / pooled control RPCs (`Spawn`, `Respawn`, `Kill`, `List`,
//!   `Metadata`, `Capture`, `SendBytes`, `Paste`, `SendKeys`, `Resize`,
//!   `SetEnv`/`GetEnv`, `SetOption`/`GetOption`, `Rename`, `Ping`, `Shutdown`).
//! - Multi-client streaming `Attach` sessions (`Fullscreen`, `Web`, `Preview`)
//!   carrying zero-overhead [`FRAME_RAW`] PTY output/input plus async
//!   `Clipboard` (OSC 52) and `Exited` notifications.
//! - `remain-on-exit` dead-pane retention: when a child exits, remaining PTY
//!   bytes are drained into the VT grid before marking the pane dead, keeping
//!   the final screen and exit code inspectable until `Respawn` or `Kill`.
//! - Resize arbitration (`Fullscreen > Web > Preview`): passive preview
//!   watchers never shrink an active fullscreen or web session.

use std::collections::HashMap;
use std::io::{IoSlice, Read, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicI64, AtomicU16, AtomicU32, AtomicU64, Ordering};
use std::sync::{Arc, Condvar, Mutex, RwLock};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use anyhow::{bail, Context, Result};
use fs2::FileExt;
use portable_pty::{native_pty_system, CommandBuilder, MasterPty, PtySize};
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};
use tokio::net::{UnixListener, UnixStream};
use tokio::sync::{mpsc, oneshot, Notify};
use tokio_util::bytes::{Buf, BytesMut};

use super::ghostty_vt::probe_ghostty_vt_library;
use super::keys::{encode_tmux_key_or_literal, wrap_bracketed_paste};
use super::protocol::{
    decode_control, CaptureFormat, ClientReq, ClientRole, DaemonResp, HandoverPaneState,
    HandoverState, PaneMeta, SpawnRequest, FRAME_CONTROL, FRAME_RAW, HANDOVER_BUFFER_MAX_BYTES,
    HANDOVER_SCHEMA_VERSION, MAX_FRAME_LEN,
};
use super::vt_backend::{
    active_vt_backend_name, create_vt_backend, reset_wedged_terminal, CommandFinishArbiter,
    CommandFinishDecision, Osc133Event, ProgramStatus, ProgramStatusState, ProgressState,
    ShellPromptPhase, TerminalProgress, VtBackend, VtEffects, VtEngineMode,
};
use super::{
    configured_scrollback_lines, lock_path_for, pid_path_for, socket_path, GATO_MUX_SESSION_ENV,
};

const DEFAULT_COLS: u16 = 80;
const DEFAULT_ROWS: u16 = 24;
const SUBSCRIBER_QUEUE_FULLSCREEN: usize = 1024;
const SUBSCRIBER_QUEUE_PREVIEW: usize = 256;
const PTY_WRITER_QUEUE_CAP: usize = 256;
const PTY_WRITE_TIMEOUT: Duration = Duration::from_secs(5);
/// Maximum time `ManagedPane::capture` waits for an active DEC 2026
/// synchronized-update frame (`CSI ? 2026 h` .. `CSI ? 2026 l`) to finish
/// before failing open and capturing the current grid.
const CAPTURE_SYNC_WAIT_MAX: Duration = Duration::from_millis(80);
/// Maximum lines rendered from the VT grid when persisting a last-screen
/// ANSI snapshot (bounded further by `snapshots::MAX_SNAPSHOT_BYTES`).
const SNAPSHOT_MAX_LINES: usize = 200;
/// Quiet period after the most recent PTY output before idle snapshot persistence fires.
const IDLE_SNAPSHOT_QUIET_MS: i64 = 5_000;
/// Minimum interval between periodic idle snapshot writes for the same pane.
const IDLE_SNAPSHOT_MIN_INTERVAL: Duration = Duration::from_secs(30);
/// Cadence of the daemon's background idle-snapshot sweep.
const IDLE_SNAPSHOT_POLL_INTERVAL: Duration = Duration::from_secs(5);

/// Host desktop/session environment variables stripped when a pane requests
/// `exclude_desktop_env` (e.g. container terminals, #3075).
const EXCLUDED_DESKTOP_VARS: &[&str] = &[
    "DISPLAY",
    "WAYLAND_DISPLAY",
    "XAUTHORITY",
    "DBUS_SESSION_BUS_ADDRESS",
    "SSH_AUTH_SOCK",
];

/// Size-owner option names shared with `src/tmux/session.rs` so cross-process
/// ownership leases work identically under both backends.
const SIZE_OWNER_OPT: &str = "@aoe_size_owner";
const SIZE_OWNER_HB_OPT: &str = "@aoe_size_owner_hb";
const SIZE_OWNER_TTL_MS: u64 = 4_000;

fn now_secs() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0)
}

fn now_ms() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as i64)
        .unwrap_or(0)
}

#[derive(Debug, Clone)]
enum SubscriberMsg {
    Raw(Arc<[u8]>),
    Control(DaemonResp),
}

struct Subscriber {
    id: u64,
    role: ClientRole,
    want_snapshot: bool,
    lagged: Arc<AtomicBool>,
    tx: mpsc::Sender<SubscriberMsg>,
}

/// RAII guard ensuring a freshly spawned child is killed and reaped if setup
/// fails before ownership transfers to `pty_reader_loop`.
struct ChildCleanupGuard {
    child: Option<Box<dyn portable_pty::Child + Send + Sync>>,
}

impl ChildCleanupGuard {
    fn new(child: Box<dyn portable_pty::Child + Send + Sync>) -> Self {
        Self { child: Some(child) }
    }

    fn take(&mut self) -> Box<dyn portable_pty::Child + Send + Sync> {
        self.child.take().expect("child already taken")
    }
}

impl Drop for ChildCleanupGuard {
    fn drop(&mut self) {
        if let Some(mut child) = self.child.take() {
            let _ = child.kill();
            let _ = child.wait();
        }
    }
}

#[derive(Default)]
struct SnapshotTrack {
    last_saved_gen: u64,
    last_saved_at: Option<Instant>,
}

struct ManagedPane {
    name: Mutex<String>,
    vt: Mutex<Box<dyn VtBackend>>,
    /// Bounded sender to this pane's dedicated blocking PTY writer thread so
    /// Tokio async tasks and `pty_reader_loop` never block or deadlock on PTY writes.
    writer_tx: Mutex<Option<mpsc::Sender<Vec<u8>>>>,
    master: Mutex<Option<Box<dyn MasterPty + Send>>>,
    child_pid: AtomicU32,
    slave_tty: Mutex<Option<String>>,
    initial_command: Mutex<String>,
    last_command: Mutex<String>,
    /// Launch working directory remembered for handover serialization.
    working_dir: Mutex<String>,
    /// Original explicit command string remembered for handover serialization.
    raw_command: Mutex<Option<String>>,
    /// Live working directory updated by OSC 7 (`file://host/path`).
    cwd: Mutex<Option<String>>,
    /// Latest structured program status updated by OSC 7501.
    program_status: Mutex<Option<ProgramStatus>>,
    /// Current shell prompt/command phase tracked from OSC 133 (`A`/`B`/`C`/`D`).
    shell_phase: Mutex<ShellPromptPhase>,
    /// Last command exit code accepted by foreground-arbitrated `OSC 133;D`.
    last_command_exit_code: Mutex<Option<i32>>,
    /// Active progress bar state updated by OSC 9;4.
    progress: Mutex<Option<TerminalProgress>>,
    /// When `true`, `pty_reader_loop` mirrors raw output chunks into
    /// `handover_buffer` (up to [`HANDOVER_BUFFER_MAX_BYTES`]) across reload handover.
    handover_buffering: AtomicBool,
    /// Bounded raw PTY byte buffer retained while handover is armed.
    handover_buffer: Mutex<Vec<u8>>,
    start_command_protected: AtomicBool,
    spawn_env: Mutex<HashMap<String, String>>,
    spawn_unset_env: Mutex<Vec<String>>,
    exclude_desktop_env: AtomicBool,
    dead: AtomicBool,
    exit_code: Mutex<Option<i32>>,
    exited_notify: Notify,
    created_at_ms: i64,
    last_activity_secs: AtomicI64,
    /// Monotonic counter incremented on every non-empty PTY output chunk.
    output_gen: AtomicU64,
    /// Wall-clock timestamp (ms since epoch) of the most recent PTY output chunk.
    last_output_ms: AtomicI64,
    /// Fast-path atomic mirror of `vt.modes().synchronized_update` (DEC 2026).
    sync_update_active: AtomicBool,
    /// Condition variable notified when DEC 2026 synchronized output ends or pane exits.
    sync_update_cv: (Mutex<bool>, Condvar),
    /// Optional snapshot directory override (used by unit tests; `None` uses `<app_dir>/snapshots`).
    snapshot_dir: Option<PathBuf>,
    /// Bookkeeping for idle/exit/kill/shutdown last-screen snapshot persistence.
    snapshot_track: Mutex<SnapshotTrack>,
    cols: AtomicU16,
    rows: AtomicU16,
    scrollback_lines: usize,
    vt_mode: VtEngineMode,
    hidden_env: Mutex<HashMap<String, String>>,
    options: Mutex<HashMap<String, String>>,
    /// Serializes concurrent PTY + VT resize operations so `master.resize`,
    /// `vt.resize`, and atomic `cols`/`rows` updates never interleave.
    resize_lock: Mutex<()>,
    /// Serializes pane lifecycle transitions (`spawn`/`respawn`/`kill`) so a
    /// concurrent `Respawn` cannot spawn an orphan child after `Kill` removed
    /// the pane from `DaemonState::panes`.
    lifecycle_lock: Mutex<()>,
    /// Permanently set once `Kill` / `KillAll` / daemon shutdown begins.
    killed: AtomicBool,
    subscribers: Mutex<Vec<Subscriber>>,
    generation: AtomicU64,
}

impl ManagedPane {
    fn new_shell_state(
        name: String,
        cols: u16,
        rows: u16,
        scrollback_lines: usize,
        vt_mode: VtEngineMode,
        snapshot_dir: Option<PathBuf>,
    ) -> Self {
        let cols = if cols == 0 { DEFAULT_COLS } else { cols };
        let rows = if rows == 0 { DEFAULT_ROWS } else { rows };
        let vt = create_vt_backend(cols, rows, scrollback_lines, vt_mode);
        let created = now_ms();
        let activity = now_secs();
        Self {
            name: Mutex::new(name),
            vt: Mutex::new(vt),
            writer_tx: Mutex::new(None),
            master: Mutex::new(None),
            child_pid: AtomicU32::new(0),
            slave_tty: Mutex::new(None),
            initial_command: Mutex::new(String::new()),
            last_command: Mutex::new(String::new()),
            working_dir: Mutex::new(String::new()),
            raw_command: Mutex::new(None),
            cwd: Mutex::new(None),
            program_status: Mutex::new(None),
            shell_phase: Mutex::new(ShellPromptPhase::Unknown),
            last_command_exit_code: Mutex::new(None),
            progress: Mutex::new(None),
            handover_buffering: AtomicBool::new(false),
            handover_buffer: Mutex::new(Vec::new()),
            start_command_protected: AtomicBool::new(false),
            spawn_env: Mutex::new(HashMap::new()),
            spawn_unset_env: Mutex::new(Vec::new()),
            exclude_desktop_env: AtomicBool::new(false),
            dead: AtomicBool::new(false),
            exit_code: Mutex::new(None),
            exited_notify: Notify::new(),
            created_at_ms: created,
            last_activity_secs: AtomicI64::new(activity),
            output_gen: AtomicU64::new(0),
            last_output_ms: AtomicI64::new(0),
            sync_update_active: AtomicBool::new(false),
            sync_update_cv: (Mutex::new(false), Condvar::new()),
            snapshot_dir,
            snapshot_track: Mutex::new(SnapshotTrack::default()),
            cols: AtomicU16::new(cols),
            rows: AtomicU16::new(rows),
            scrollback_lines,
            vt_mode,
            hidden_env: Mutex::new(HashMap::new()),
            options: Mutex::new(HashMap::new()),
            resize_lock: Mutex::new(()),
            lifecycle_lock: Mutex::new(()),
            killed: AtomicBool::new(false),
            subscribers: Mutex::new(Vec::new()),
            generation: AtomicU64::new(0),
        }
    }

    fn current_name(&self) -> String {
        self.name.lock().unwrap_or_else(|p| p.into_inner()).clone()
    }

    #[allow(clippy::too_many_arguments)]
    fn spawn_process(
        self: &Arc<Self>,
        working_dir: &str,
        command: Option<&str>,
        env: &HashMap<String, String>,
        unset_env: &[String],
        exclude_desktop_env: bool,
        reset_vt: bool,
    ) -> Result<()> {
        if self.killed.load(Ordering::Acquire) {
            bail!(
                "Cannot spawn pane '{}': session was killed",
                self.current_name()
            );
        }
        let wd = Path::new(working_dir);
        if !wd.is_dir() {
            bail!(
                "Cannot spawn pane '{}': working directory '{}' does not exist or is not a directory",
                self.current_name(),
                working_dir
            );
        }

        let cols = self.cols.load(Ordering::Acquire).max(1);
        let rows = self.rows.load(Ordering::Acquire).max(1);
        let pane_name = self.current_name();

        let pty_system = native_pty_system();
        let pair = pty_system
            .openpty(PtySize {
                rows,
                cols,
                pixel_width: 0,
                pixel_height: 0,
            })
            .context("openpty failed")?;

        let (mut cmd, initial_cmd) = build_command(
            working_dir,
            command,
            env,
            unset_env,
            exclude_desktop_env,
            &pane_name,
        );
        // Never leak an enclosing outer tmux environment into native mux panes.
        cmd.env_remove("TMUX");
        cmd.env_remove("TMUX_PANE");

        #[cfg(unix)]
        let slave_tty = resolve_slave_tty(pair.master.as_ref());
        #[cfg(not(unix))]
        let slave_tty: Option<String> = None;

        let mut child_guard = ChildCleanupGuard::new(
            pair.slave
                .spawn_command(cmd)
                .with_context(|| format!("spawn pane process for '{}'", pane_name))?,
        );
        // Critical: drop slave immediately in parent so master observes EOF when
        // the child exits, enabling reliable remain-on-exit detection.
        drop(pair.slave);

        let pid = child_guard
            .child
            .as_ref()
            .and_then(|c| c.process_id())
            .unwrap_or(0);
        let reader = pair
            .master
            .try_clone_reader()
            .context("clone PTY master reader")?;
        let mut writer = pair
            .master
            .take_writer()
            .context("take PTY master writer")?;

        let (writer_tx, mut writer_rx) = mpsc::channel::<Vec<u8>>(PTY_WRITER_QUEUE_CAP);
        let writer_thread_name = format!(
            "mux-pty-wr-{}",
            pane_name.chars().take(20).collect::<String>()
        );
        std::thread::Builder::new()
            .name(writer_thread_name)
            .spawn(move || {
                while let Some(chunk) = writer_rx.blocking_recv() {
                    if writer.write_all(&chunk).is_err() {
                        break;
                    }
                    let _ = writer.flush();
                }
            })
            .context("spawn PTY writer thread")?;

        let my_gen = self.generation.fetch_add(1, Ordering::AcqRel) + 1;

        if reset_vt {
            let fresh_vt = create_vt_backend(cols, rows, self.scrollback_lines, self.vt_mode);
            *self.vt.lock().unwrap_or_else(|p| p.into_inner()) = fresh_vt;
            self.set_sync_update_active(false);
        }
        *self.master.lock().unwrap_or_else(|p| p.into_inner()) = Some(pair.master);
        *self.writer_tx.lock().unwrap_or_else(|p| p.into_inner()) = Some(writer_tx);
        self.child_pid.store(pid, Ordering::Release);
        *self.slave_tty.lock().unwrap_or_else(|p| p.into_inner()) = slave_tty;
        *self
            .initial_command
            .lock()
            .unwrap_or_else(|p| p.into_inner()) = initial_cmd.clone();
        *self.last_command.lock().unwrap_or_else(|p| p.into_inner()) = initial_cmd;
        *self.working_dir.lock().unwrap_or_else(|p| p.into_inner()) = working_dir.to_string();
        *self.raw_command.lock().unwrap_or_else(|p| p.into_inner()) = command.map(str::to_string);
        *self.cwd.lock().unwrap_or_else(|p| p.into_inner()) = Some(working_dir.to_string());
        if reset_vt {
            *self
                .program_status
                .lock()
                .unwrap_or_else(|p| p.into_inner()) = None;
            *self.shell_phase.lock().unwrap_or_else(|p| p.into_inner()) = ShellPromptPhase::Unknown;
            *self
                .last_command_exit_code
                .lock()
                .unwrap_or_else(|p| p.into_inner()) = None;
            *self.progress.lock().unwrap_or_else(|p| p.into_inner()) = None;
        }
        self.start_command_protected.store(
            command.is_some_and(|c| c.contains(crate::tmux::utils::PANE_ENV_FILE_PREFIX)),
            Ordering::Release,
        );
        *self.spawn_env.lock().unwrap_or_else(|p| p.into_inner()) = env.clone();
        *self
            .spawn_unset_env
            .lock()
            .unwrap_or_else(|p| p.into_inner()) = unset_env.to_vec();
        self.exclude_desktop_env
            .store(exclude_desktop_env, Ordering::Release);
        self.dead.store(false, Ordering::Release);
        *self.exit_code.lock().unwrap_or_else(|p| p.into_inner()) = None;
        self.last_activity_secs.store(now_secs(), Ordering::Release);

        let pane = Arc::clone(self);
        let thread_name = format!("mux-pty-{}", pane_name.chars().take(24).collect::<String>());
        // Keep `child_guard` armed until the reader thread itself starts running
        // so a failed `thread::Builder::spawn` drops the closure and kills/reaps
        // the child instead of leaking a zombie.
        if let Err(err) = std::thread::Builder::new()
            .name(thread_name)
            .spawn(move || {
                let child = child_guard.take();
                pty_reader_loop(pane, my_gen, reader, child);
            })
        {
            *self.writer_tx.lock().unwrap_or_else(|p| p.into_inner()) = None;
            *self.master.lock().unwrap_or_else(|p| p.into_inner()) = None;
            self.dead.store(true, Ordering::Release);
            return Err(err).context("spawn PTY reader thread");
        }

        Ok(())
    }

    async fn write_pty_async(&self, bytes: Vec<u8>) -> Result<()> {
        if bytes.is_empty() {
            return Ok(());
        }
        if self.dead.load(Ordering::Acquire) {
            bail!("pane '{}' is dead", self.current_name());
        }
        let tx = self
            .writer_tx
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .clone();
        let Some(tx) = tx else {
            bail!("pane '{}' has no active PTY writer", self.current_name());
        };
        let len = bytes.len();
        match tokio::time::timeout(PTY_WRITE_TIMEOUT, tx.send(bytes)).await {
            Ok(Ok(())) => {
                self.last_activity_secs.store(now_secs(), Ordering::Release);
                Ok(())
            }
            Ok(Err(_)) => bail!(
                "write {} bytes to pane '{}': PTY writer closed",
                len,
                self.current_name()
            ),
            Err(_) => bail!(
                "write {} bytes to pane '{}': timed out waiting for PTY input queue",
                len,
                self.current_name()
            ),
        }
    }

    /// Non-blocking write path used by `pty_reader_loop` for VT query replies
    /// (DSR/DA/OSC 10/11) so the reader can never deadlock against a stalled paste.
    fn try_write_pty(&self, bytes: Vec<u8>) {
        if bytes.is_empty() || self.dead.load(Ordering::Acquire) {
            return;
        }
        let tx = self
            .writer_tx
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .clone();
        if let Some(tx) = tx {
            if tx.try_send(bytes).is_ok() {
                self.last_activity_secs.store(now_secs(), Ordering::Release);
            }
        }
    }

    fn broadcast_raw(&self, chunk: &[u8]) {
        if chunk.is_empty() {
            return;
        }
        let mut subs = self.subscribers.lock().unwrap_or_else(|p| p.into_inner());
        if subs.is_empty() {
            return;
        }
        let shared: Arc<[u8]> = Arc::from(chunk);
        subs.retain(|sub| {
            // If a snapshot-capable preview subscriber is already flagged lagged,
            // skip enqueuing torn raw fragments until its resync Snapshot runs.
            if sub.want_snapshot && sub.lagged.load(Ordering::Relaxed) {
                return !sub.tx.is_closed();
            }
            match sub.tx.try_send(SubscriberMsg::Raw(Arc::clone(&shared))) {
                Ok(()) => true,
                Err(mpsc::error::TrySendError::Full(_)) => {
                    if sub.role == ClientRole::Preview && sub.want_snapshot {
                        // Mark lagged so the attach loop sends a fresh Snapshot
                        // instead of feeding corrupted mid-ANSI fragments.
                        sub.lagged.store(true, Ordering::Release);
                        true
                    } else {
                        // Drop hopelessly stalled fullscreen/web/raw subscribers so
                        // they reconnect cleanly instead of seeing corrupted VT state.
                        false
                    }
                }
                Err(mpsc::error::TrySendError::Closed(_)) => false,
            }
        });
    }

    fn broadcast_control(&self, resp: DaemonResp) {
        let mut subs = self.subscribers.lock().unwrap_or_else(|p| p.into_inner());
        if subs.is_empty() {
            return;
        }
        subs.retain(
            |sub| match sub.tx.try_send(SubscriberMsg::Control(resp.clone())) {
                Ok(()) => true,
                Err(mpsc::error::TrySendError::Full(_)) => {
                    if sub.role == ClientRole::Preview && sub.want_snapshot {
                        sub.lagged.store(true, Ordering::Release);
                    }
                    true
                }
                Err(mpsc::error::TrySendError::Closed(_)) => false,
            },
        );
    }

    fn has_preview_snapshot_subscribers(&self) -> bool {
        self.subscribers
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .iter()
            .any(|s| s.role == ClientRole::Preview && s.want_snapshot)
    }

    fn broadcast_preview_control(&self, resp: DaemonResp) {
        let mut subs = self.subscribers.lock().unwrap_or_else(|p| p.into_inner());
        subs.retain(|sub| {
            if sub.role != ClientRole::Preview || !sub.want_snapshot {
                return !sub.tx.is_closed();
            }
            match sub.tx.try_send(SubscriberMsg::Control(resp.clone())) {
                Ok(()) => true,
                Err(mpsc::error::TrySendError::Full(_)) => {
                    sub.lagged.store(true, Ordering::Release);
                    true
                }
                Err(mpsc::error::TrySendError::Closed(_)) => false,
            }
        });
    }

    fn set_sync_update_active(&self, active: bool) {
        let prev = self.sync_update_active.swap(active, Ordering::AcqRel);
        if prev != active {
            let (lock, cv) = &self.sync_update_cv;
            let mut guard = lock.lock().unwrap_or_else(|p| p.into_inner());
            *guard = active;
            if !active {
                cv.notify_all();
            }
        }
    }

    /// Wait briefly while the child application holds DEC 2026 synchronized
    /// output (`CSI ? 2026 h` .. `CSI ? 2026 l`) so one-shot `capture` never
    /// snapshots an Ink/Antigravity frame mid-clear (which otherwise flashes
    /// blank or jumps to stale scrollback). Fails open after `max_wait`.
    fn wait_for_sync_update_end(&self, max_wait: Duration) {
        if !self.sync_update_active.load(Ordering::Acquire) || self.dead.load(Ordering::Acquire) {
            return;
        }
        let deadline = Instant::now() + max_wait;
        let (lock, cv) = &self.sync_update_cv;
        let mut guard = lock.lock().unwrap_or_else(|p| p.into_inner());
        while *guard && !self.dead.load(Ordering::Acquire) {
            let Some(rem) = deadline.checked_duration_since(Instant::now()) else {
                break;
            };
            if rem.is_zero() {
                break;
            }
            let (g, res) = cv
                .wait_timeout(guard, rem)
                .unwrap_or_else(|p| p.into_inner());
            guard = g;
            if res.timed_out() {
                break;
            }
        }
    }

    /// Resolve the AoE session ID (`AOE_INSTANCE_ID`) for agent panes so
    /// last-screen snapshots persist under `<app_dir>/snapshots/<id>.ansi`.
    /// Auxiliary terminal/tool panes return `None` so they never overwrite the
    /// agent conversation snapshot.
    fn snapshot_session_id(&self) -> Option<String> {
        let name = self.current_name();
        if name.starts_with(crate::tmux::TERMINAL_PREFIX)
            || name.starts_with(crate::tmux::CONTAINER_TERMINAL_PREFIX)
            || name.starts_with(crate::tmux::TOOL_PREFIX)
            || name.starts_with("aoe_term_")
            || name.starts_with("aoe_cterm_")
            || name.starts_with("aoe_tool_")
            || name.starts_with("aoe_dev_term_")
            || name.starts_with("aoe_dev_cterm_")
            || name.starts_with("aoe_dev_tool_")
        {
            return None;
        }
        let from_hidden = self
            .hidden_env
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .get(crate::tmux::env::AOE_INSTANCE_ID_KEY)
            .cloned();
        let id = from_hidden.or_else(|| {
            self.spawn_env
                .lock()
                .unwrap_or_else(|p| p.into_inner())
                .get(crate::tmux::env::AOE_INSTANCE_ID_KEY)
                .cloned()
        })?;
        crate::session::snapshots::is_valid_snapshot_session_id(&id).then_some(id)
    }

    /// Persist the pane's current VT screen as a `<session_id>.ansi` snapshot.
    /// When `force` is `false` (periodic idle sweep), enforces quiet time,
    /// throttle interval, and skips active DEC 2026 synchronized frames.
    fn persist_snapshot_blocking(
        &self,
        force: bool,
        quiet_ms: i64,
        min_interval: Duration,
    ) -> bool {
        let Some(session_id) = self.snapshot_session_id() else {
            return false;
        };
        let gen = self.output_gen.load(Ordering::Acquire);
        if !force {
            if gen == 0 || self.dead.load(Ordering::Acquire) {
                return false;
            }
            if self.sync_update_active.load(Ordering::Acquire) {
                return false;
            }
            let last_out = self.last_output_ms.load(Ordering::Acquire);
            if last_out == 0 || now_ms().saturating_sub(last_out) < quiet_ms {
                return false;
            }
        }
        {
            let track = self
                .snapshot_track
                .lock()
                .unwrap_or_else(|p| p.into_inner());
            if track.last_saved_at.is_some() && track.last_saved_gen == gen {
                return false;
            }
            if !force
                && track
                    .last_saved_at
                    .is_some_and(|t| t.elapsed() < min_interval)
            {
                return false;
            }
        }

        let ansi = {
            let mut vt = self.vt.lock().unwrap_or_else(|p| p.into_inner());
            if !force && vt.modes().synchronized_update {
                return false;
            }
            vt.render_ansi_rows(Some(SNAPSHOT_MAX_LINES)).0
        };

        let result = match self.snapshot_dir.as_deref() {
            Some(dir) => {
                crate::session::snapshots::save_session_snapshot_in_dir(dir, &session_id, &ansi)
            }
            None => crate::session::snapshots::save_session_snapshot(&session_id, &ansi),
        };

        match result {
            Ok(written) => {
                let mut track = self
                    .snapshot_track
                    .lock()
                    .unwrap_or_else(|p| p.into_inner());
                track.last_saved_gen = gen;
                track.last_saved_at = Some(Instant::now());
                written
            }
            Err(e) => {
                tracing::debug!(
                    target: "mux.daemon",
                    session = %session_id,
                    error = %e,
                    "failed to persist last-screen snapshot"
                );
                false
            }
        }
    }

    /// Atomically apply an optional initial attach resize, optionally build a
    /// VT `Snapshot`, and register a subscriber while holding `vt -> subscribers`
    /// (matching `pty_reader_loop`'s lock order). Guarantees zero duplicated and
    /// zero dropped bytes between the initial snapshot and live `FRAME_RAW`
    /// delivery, and returns the exit generation already reported by the
    /// snapshot (`0` when live or `want_snapshot == false`).
    fn attach_subscriber(
        &self,
        id: u64,
        role: ClientRole,
        want_snapshot: bool,
        cols: u16,
        rows: u16,
    ) -> Result<(
        mpsc::Receiver<SubscriberMsg>,
        Arc<AtomicBool>,
        Option<DaemonResp>,
        u64,
    )> {
        let _resize_guard = self.resize_lock.lock().unwrap_or_else(|p| p.into_inner());
        if cols > 0 && rows > 0 {
            let _ = self.resize_arbitrated_locked(cols, rows, role, None)?;
        }

        let cap = if role == ClientRole::Fullscreen {
            SUBSCRIBER_QUEUE_FULLSCREEN
        } else {
            SUBSCRIBER_QUEUE_PREVIEW
        };
        let (tx, rx) = mpsc::channel(cap);
        let lagged = Arc::new(AtomicBool::new(false));

        let mut vt = self.vt.lock().unwrap_or_else(|p| p.into_inner());
        let (snap, sent_exit_gen) = if want_snapshot {
            let dead = self.dead.load(Ordering::Acquire);
            let exit_gen = if dead {
                self.generation.load(Ordering::Acquire)
            } else {
                0
            };
            let exit_code = *self.exit_code.lock().unwrap_or_else(|p| p.into_inner());
            (
                Some(Self::snapshot_from_vt(&mut **vt, dead, exit_code)),
                exit_gen,
            )
        } else {
            (None, 0)
        };

        let mut subs = self.subscribers.lock().unwrap_or_else(|p| p.into_inner());
        subs.push(Subscriber {
            id,
            role,
            want_snapshot,
            lagged: Arc::clone(&lagged),
            tx,
        });
        drop(subs);
        drop(vt);
        Ok((rx, lagged, snap, sent_exit_gen))
    }

    /// Atomically drain stale queued chunks, clear the `lagged` flag, and build
    /// a fresh authoritative `Snapshot` under the `vt` lock so no concurrent PTY
    /// bytes can be duplicated or skipped during lag recovery.
    fn resync_snapshot(
        &self,
        sub_rx: &mut mpsc::Receiver<SubscriberMsg>,
        lagged: &AtomicBool,
    ) -> (DaemonResp, u64) {
        let mut vt = self.vt.lock().unwrap_or_else(|p| p.into_inner());
        while sub_rx.try_recv().is_ok() {}
        lagged.store(false, Ordering::Release);
        let dead = self.dead.load(Ordering::Acquire);
        let exit_gen = if dead {
            self.generation.load(Ordering::Acquire)
        } else {
            0
        };
        let exit_code = *self.exit_code.lock().unwrap_or_else(|p| p.into_inner());
        (Self::snapshot_from_vt(&mut **vt, dead, exit_code), exit_gen)
    }

    fn remove_subscriber(&self, id: u64) {
        let mut subs = self.subscribers.lock().unwrap_or_else(|p| p.into_inner());
        subs.retain(|s| s.id != id);
    }

    fn max_subscriber_role(&self) -> Option<ClientRole> {
        let subs = self.subscribers.lock().unwrap_or_else(|p| p.into_inner());
        subs.iter().map(|s| s.role).max()
    }

    fn attached_count(&self) -> usize {
        self.subscribers
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .iter()
            .filter(|s| s.role == ClientRole::Fullscreen)
            .count()
    }

    /// Resize the PTY and VT grid if `role` wins resize arbitration
    /// (`Fullscreen > Web > Preview`) and respects any active `@aoe_size_owner`.
    ///
    /// Returns `Ok(true)` when the pane geometry actually changed.
    fn resize_arbitrated(
        &self,
        cols: u16,
        rows: u16,
        role: ClientRole,
        owner: Option<&str>,
    ) -> Result<bool> {
        let _resize_guard = self.resize_lock.lock().unwrap_or_else(|p| p.into_inner());
        self.resize_arbitrated_locked(cols, rows, role, owner)
    }

    /// Inner resize body; caller must hold `self.resize_lock`.
    fn resize_arbitrated_locked(
        &self,
        cols: u16,
        rows: u16,
        role: ClientRole,
        owner: Option<&str>,
    ) -> Result<bool> {
        if cols == 0 || rows == 0 {
            return Ok(false);
        }

        // Priority arbitration: never allow a lower-priority client (e.g. Preview)
        // to shrink or stomp a higher-priority active client (Fullscreen or Web).
        if let Some(highest) = self.max_subscriber_role() {
            if role < highest {
                return Ok(false);
            }
        }

        // Honor explicit cross-process size-owner lease when not Fullscreen.
        if role != ClientRole::Fullscreen {
            if let Some(active_owner) = self.active_size_owner() {
                if owner != Some(active_owner.as_str()) {
                    return Ok(false);
                }
            }
        }

        let prev_cols = self.cols.load(Ordering::Acquire);
        let prev_rows = self.rows.load(Ordering::Acquire);
        if prev_cols == cols && prev_rows == rows {
            return Ok(false);
        }

        if let Some(master) = self
            .master
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .as_ref()
        {
            let _ = master.resize(PtySize {
                rows,
                cols,
                pixel_width: 0,
                pixel_height: 0,
            });
        }
        {
            let mut vt = self.vt.lock().unwrap_or_else(|p| p.into_inner());
            vt.resize(cols, rows);
        }
        self.cols.store(cols, Ordering::Release);
        self.rows.store(rows, Ordering::Release);

        // Notify preview subscribers with a lightweight in-place `Resized`
        // control frame instead of a premature full `Snapshot`: the child has
        // just received `SIGWINCH` and has not redrawn yet, so tearing down
        // the client's local VT grid and replaying pre-reflow scrollback causes
        // a visible jump before the child's real redraw arrives over FRAME_RAW.
        if self.has_preview_snapshot_subscribers() {
            self.broadcast_preview_control(DaemonResp::Resized { cols, rows });
        }

        Ok(true)
    }

    fn active_size_owner(&self) -> Option<String> {
        let opts = self.options.lock().unwrap_or_else(|p| p.into_inner());
        let owner = opts.get(SIZE_OWNER_OPT)?.trim();
        if owner.is_empty() {
            return None;
        }
        let hb_ms: u64 = opts.get(SIZE_OWNER_HB_OPT)?.trim().parse().ok()?;
        let now = now_ms().max(0) as u64;
        if now.saturating_sub(hb_ms) <= SIZE_OWNER_TTL_MS {
            Some(owner.to_string())
        } else {
            None
        }
    }

    fn live_current_command(&self) -> String {
        if self.dead.load(Ordering::Acquire) {
            return self
                .last_command
                .lock()
                .unwrap_or_else(|p| p.into_inner())
                .clone();
        }

        #[cfg(unix)]
        let fg_pid = {
            let guard = self.master.lock().unwrap_or_else(|p| p.into_inner());
            guard
                .as_ref()
                .and_then(|m| m.process_group_leader())
                .and_then(|p| u32::try_from(p).ok())
                .filter(|&p| p > 1)
        };
        #[cfg(not(unix))]
        let fg_pid: Option<u32> = None;

        let child_pid = self.child_pid.load(Ordering::Acquire);
        let resolved = fg_pid.and_then(process_name_for_pid).or_else(|| {
            (child_pid > 1)
                .then(|| process_name_for_pid(child_pid))
                .flatten()
        });

        if let Some(cmd) = resolved {
            *self.last_command.lock().unwrap_or_else(|p| p.into_inner()) = cmd.clone();
            cmd
        } else {
            self.initial_command
                .lock()
                .unwrap_or_else(|p| p.into_inner())
                .clone()
        }
    }

    /// Apply structured protocol side effects (`OSC 7501`, `OSC 133`, `OSC 7`,
    /// `OSC 9;4`) extracted from a PTY chunk, guarding `OSC 133;D` with
    /// foreground-process arbitration so nested TUIs never falsely retire active
    /// agent status.
    fn apply_protocol_effects(
        &self,
        effects: &VtEffects,
        alternate_screen: bool,
        foreground_override: Option<&str>,
    ) {
        if let Some(ref cwd) = effects.cwd {
            *self.cwd.lock().unwrap_or_else(|p| p.into_inner()) = Some(cwd.clone());
        }
        if let Some(ref status) = effects.program_status {
            let mut slot = self
                .program_status
                .lock()
                .unwrap_or_else(|p| p.into_inner());
            if status.state == ProgramStatusState::Clear {
                *slot = None;
            } else {
                *slot = Some(status.clone());
            }
        }
        if let Some(progress) = effects.progress {
            let mut slot = self.progress.lock().unwrap_or_else(|p| p.into_inner());
            if progress.state == ProgressState::Hidden {
                *slot = None;
            } else {
                *slot = Some(progress);
            }
        }
        if !effects.osc133.is_empty() {
            let mut resolved_fg: Option<String> = foreground_override.map(str::to_string);
            for &ev in &effects.osc133 {
                match ev {
                    Osc133Event::PromptStart => {
                        if !alternate_screen {
                            *self.shell_phase.lock().unwrap_or_else(|p| p.into_inner()) =
                                ShellPromptPhase::Prompt;
                        }
                    }
                    Osc133Event::CommandStart => {
                        if !alternate_screen {
                            *self.shell_phase.lock().unwrap_or_else(|p| p.into_inner()) =
                                ShellPromptPhase::Input;
                        }
                    }
                    Osc133Event::CommandExecuted => {
                        if !alternate_screen {
                            *self.shell_phase.lock().unwrap_or_else(|p| p.into_inner()) =
                                ShellPromptPhase::Executing;
                        }
                    }
                    Osc133Event::CommandFinished { exit_code } => {
                        if resolved_fg.is_none() {
                            let live = self.live_current_command();
                            if !live.is_empty() {
                                resolved_fg = Some(live);
                            }
                        }
                        let current_status = self
                            .program_status
                            .lock()
                            .unwrap_or_else(|p| p.into_inner())
                            .clone();
                        let decision = CommandFinishArbiter::arbitrate(
                            exit_code,
                            resolved_fg.as_deref(),
                            alternate_screen,
                            current_status.as_ref(),
                        );
                        if let CommandFinishDecision::Accepted {
                            exit_code,
                            retire_program_status,
                        } = decision
                        {
                            *self.shell_phase.lock().unwrap_or_else(|p| p.into_inner()) =
                                ShellPromptPhase::Finished;
                            *self
                                .last_command_exit_code
                                .lock()
                                .unwrap_or_else(|p| p.into_inner()) = exit_code;
                            if retire_program_status {
                                *self
                                    .program_status
                                    .lock()
                                    .unwrap_or_else(|p| p.into_inner()) = None;
                            }
                        }
                    }
                }
            }
        }
    }

    /// Reset wedged TUI modes on this pane without killing the child process,
    /// broadcasting the reset sequence to all attached clients.
    fn reset_terminal(&self) {
        let reset_seq = {
            let mut vt = self.vt.lock().unwrap_or_else(|p| p.into_inner());
            let seq = reset_wedged_terminal(&mut **vt);
            self.broadcast_raw(&seq);
            seq
        };
        let _ = reset_seq;
        self.set_sync_update_active(false);
    }

    /// Append raw bytes into the handover buffer while handover buffering is
    /// armed, enforcing the bounded [`HANDOVER_BUFFER_MAX_BYTES`] cap (retaining
    /// the freshest tail if the cap is exceeded).
    fn append_handover_bytes(&self, chunk: &[u8]) {
        if chunk.is_empty() {
            return;
        }
        let mut buf = self
            .handover_buffer
            .lock()
            .unwrap_or_else(|p| p.into_inner());
        if chunk.len() >= HANDOVER_BUFFER_MAX_BYTES {
            buf.clear();
            buf.extend_from_slice(&chunk[chunk.len() - HANDOVER_BUFFER_MAX_BYTES..]);
            return;
        }
        let overflow = buf
            .len()
            .saturating_add(chunk.len())
            .saturating_sub(HANDOVER_BUFFER_MAX_BYTES);
        if overflow > 0 {
            buf.drain(..overflow);
        }
        buf.extend_from_slice(chunk);
    }

    /// Enable handover buffering and capture a complete serializable
    /// [`HandoverPaneState`] snapshot for daemon reload preservation.
    fn capture_handover_state(&self) -> HandoverPaneState {
        self.handover_buffering.store(true, Ordering::Release);
        let meta = self.metadata();
        let (vt_rehydrate_bytes, buffered_output) = {
            let mut vt = self.vt.lock().unwrap_or_else(|p| p.into_inner());
            let rehydrate = vt.rehydrate_vt();
            let buffered = std::mem::take(
                &mut *self
                    .handover_buffer
                    .lock()
                    .unwrap_or_else(|p| p.into_inner()),
            );
            (rehydrate, buffered)
        };
        let working_dir = meta.cwd.clone().unwrap_or_else(|| {
            self.working_dir
                .lock()
                .unwrap_or_else(|p| p.into_inner())
                .clone()
        });
        let command = self
            .raw_command
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .clone();
        let spawn_env = self
            .spawn_env
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .clone();
        let unset_env = self
            .spawn_unset_env
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .clone();
        let exclude_desktop_env = self.exclude_desktop_env.load(Ordering::Acquire);
        let hidden_env = self
            .hidden_env
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .clone();
        let options = self
            .options
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .clone();

        HandoverPaneState {
            meta,
            working_dir,
            command,
            spawn_env,
            unset_env,
            exclude_desktop_env,
            hidden_env,
            options,
            scrollback_lines: self.scrollback_lines,
            vt_rehydrate_bytes,
            buffered_output,
        }
    }

    /// Reconstruct a preserved pane from a serialized [`HandoverPaneState`]
    /// snapshot (rehydrating its VT grid, buffered output tail, metadata,
    /// env, and options so a reloaded daemon preserves state seamlessly).
    fn from_handover_state(
        saved: HandoverPaneState,
        vt_mode: VtEngineMode,
        snapshot_dir: Option<PathBuf>,
    ) -> Self {
        let pane = Self::new_shell_state(
            saved.meta.name.clone(),
            saved.meta.cols,
            saved.meta.rows,
            saved.scrollback_lines.max(100),
            vt_mode,
            snapshot_dir,
        );
        {
            let mut vt = pane.vt.lock().unwrap_or_else(|p| p.into_inner());
            if !saved.vt_rehydrate_bytes.is_empty() {
                let _ = vt.process(&saved.vt_rehydrate_bytes);
            }
            if !saved.buffered_output.is_empty() {
                let _ = vt.process(&saved.buffered_output);
            }
        }
        *pane.working_dir.lock().unwrap_or_else(|p| p.into_inner()) = saved.working_dir;
        *pane.raw_command.lock().unwrap_or_else(|p| p.into_inner()) = saved.command;
        *pane
            .initial_command
            .lock()
            .unwrap_or_else(|p| p.into_inner()) = saved.meta.current_command.clone();
        *pane.last_command.lock().unwrap_or_else(|p| p.into_inner()) = saved.meta.current_command;
        pane.start_command_protected
            .store(saved.meta.start_command_protected, Ordering::Release);
        *pane.cwd.lock().unwrap_or_else(|p| p.into_inner()) = saved.meta.cwd;
        *pane
            .program_status
            .lock()
            .unwrap_or_else(|p| p.into_inner()) = saved.meta.program_status;
        *pane.shell_phase.lock().unwrap_or_else(|p| p.into_inner()) = saved.meta.shell_phase;
        *pane
            .last_command_exit_code
            .lock()
            .unwrap_or_else(|p| p.into_inner()) = saved.meta.last_command_exit_code;
        *pane.progress.lock().unwrap_or_else(|p| p.into_inner()) = saved.meta.progress;
        *pane.spawn_env.lock().unwrap_or_else(|p| p.into_inner()) = saved.spawn_env;
        *pane
            .spawn_unset_env
            .lock()
            .unwrap_or_else(|p| p.into_inner()) = saved.unset_env;
        pane.exclude_desktop_env
            .store(saved.exclude_desktop_env, Ordering::Release);
        *pane.hidden_env.lock().unwrap_or_else(|p| p.into_inner()) = saved.hidden_env;
        *pane.options.lock().unwrap_or_else(|p| p.into_inner()) = saved.options;
        *pane.slave_tty.lock().unwrap_or_else(|p| p.into_inner()) = saved.meta.slave_tty;
        pane.last_activity_secs
            .store(saved.meta.last_activity_secs, Ordering::Release);
        // Preserved snapshot panes start marked dead until reattached/respawned
        // by a live PTY owner, retaining full scrollback & exit metadata.
        pane.dead.store(true, Ordering::Release);
        *pane.exit_code.lock().unwrap_or_else(|p| p.into_inner()) = saved.meta.exit_code;
        pane
    }

    fn metadata(&self) -> PaneMeta {
        let dead = self.dead.load(Ordering::Acquire);
        let exit_code = *self.exit_code.lock().unwrap_or_else(|p| p.into_inner());
        let current_command = self.live_current_command();
        let pid_raw = self.child_pid.load(Ordering::Acquire);
        let pid = (pid_raw > 1).then_some(pid_raw);
        let slave_tty = self
            .slave_tty
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .clone();
        let cwd = self.cwd.lock().unwrap_or_else(|p| p.into_inner()).clone();
        let program_status = self
            .program_status
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .clone();
        let shell_phase = *self.shell_phase.lock().unwrap_or_else(|p| p.into_inner());
        let last_command_exit_code = *self
            .last_command_exit_code
            .lock()
            .unwrap_or_else(|p| p.into_inner());
        let progress = *self.progress.lock().unwrap_or_else(|p| p.into_inner());
        let (title, cursor, modes, history_size, cols, rows) = {
            let mut vt = self.vt.lock().unwrap_or_else(|p| p.into_inner());
            let (c, r) = vt.size();
            (vt.title(), vt.cursor(), vt.modes(), vt.history_size(), c, r)
        };

        PaneMeta {
            name: self.current_name(),
            dead,
            exit_code,
            current_command,
            pid,
            slave_tty,
            title,
            created_at_ms: self.created_at_ms,
            last_activity_secs: self.last_activity_secs.load(Ordering::Acquire),
            cols,
            rows,
            attached_clients: self.attached_count(),
            modes,
            cursor,
            history_size,
            start_command_protected: self.start_command_protected.load(Ordering::Acquire),
            cwd,
            program_status,
            shell_phase,
            last_command_exit_code,
            progress,
        }
    }

    fn snapshot_from_vt(vt: &mut dyn VtBackend, dead: bool, exit_code: Option<i32>) -> DaemonResp {
        let (cols, rows) = vt.size();
        let vt_bytes = vt.rehydrate_vt();
        let history_size = vt.history_size();
        let total_lines = history_size + usize::from(rows);
        // Leave `ansi_rows` empty: all attach/preview clients rehydrate from
        // `vt_bytes`, avoiding wasted full-scrollback ANSI rendering under lock.
        DaemonResp::Snapshot {
            vt_bytes,
            ansi_rows: String::new(),
            total_lines,
            cursor: vt.cursor(),
            modes: vt.modes(),
            cols,
            rows,
            history_size,
            dead,
            exit_code,
        }
    }

    fn snapshot(&self) -> DaemonResp {
        let mut vt = self.vt.lock().unwrap_or_else(|p| p.into_inner());
        let dead = self.dead.load(Ordering::Acquire);
        let exit_code = *self.exit_code.lock().unwrap_or_else(|p| p.into_inner());
        Self::snapshot_from_vt(&mut **vt, dead, exit_code)
    }

    fn capture(
        &self,
        lines: Option<usize>,
        format: CaptureFormat,
        include_scrollback: bool,
    ) -> DaemonResp {
        // Avoid capturing Ink/Antigravity mid-clear while DEC 2026 synchronized
        // output is open; wait briefly until the frame closes (fail-open cap).
        self.wait_for_sync_update_end(CAPTURE_SYNC_WAIT_MAX);

        let dead = self.dead.load(Ordering::Acquire);
        let exit_code = *self.exit_code.lock().unwrap_or_else(|p| p.into_inner());
        let mut vt = self.vt.lock().unwrap_or_else(|p| p.into_inner());
        let (cols, rows) = vt.size();
        let effective_lines = if include_scrollback {
            lines
        } else {
            let visible = rows.max(1) as usize;
            Some(lines.map_or(visible, |l| l.min(visible)))
        };

        let (text, total_lines) = match format {
            CaptureFormat::Plain => {
                let text = vt.render_plain(effective_lines);
                let count = text.lines().count();
                (text, count)
            }
            CaptureFormat::Ansi => vt.render_ansi_rows(effective_lines),
            CaptureFormat::Vt => {
                let bytes = vt.rehydrate_vt();
                let text = String::from_utf8_lossy(&bytes).into_owned();
                (text, rows as usize)
            }
        };

        DaemonResp::Captured {
            text,
            total_lines,
            cursor: vt.cursor(),
            modes: vt.modes(),
            cols,
            rows,
            history_size: vt.history_size(),
            dead,
            exit_code,
        }
    }

    /// Permanently mark this pane killed under `lifecycle_lock`, persist its
    /// final snapshot, and terminate any live child process tree. Serializes
    /// against `handle_respawn` so a concurrent respawn cannot orphan a child.
    fn mark_killed_and_terminate_blocking(&self) {
        self.killed.store(true, Ordering::Release);
        let _lifecycle = self
            .lifecycle_lock
            .lock()
            .unwrap_or_else(|p| p.into_inner());
        self.persist_snapshot_blocking(true, 0, Duration::ZERO);
        self.kill_live_child_blocking();
    }

    /// Safely terminate the child process tree ONLY if the pane is still live
    /// (verified against this daemon's PID so recycled PIDs are never signaled).
    fn kill_live_child_blocking(&self) {
        if self.dead.load(Ordering::Acquire) {
            // Pane already exited: never signal a potentially recycled PID.
            *self.writer_tx.lock().unwrap_or_else(|p| p.into_inner()) = None;
            *self.master.lock().unwrap_or_else(|p| p.into_inner()) = None;
            return;
        }
        let pid = self.child_pid.load(Ordering::Acquire);
        // Drop writer sender first so the writer thread drops the master write fd
        // and cooperative processes receive EOF/SIGHUP.
        *self.writer_tx.lock().unwrap_or_else(|p| p.into_inner()) = None;
        if pid > 1 {
            crate::process::kill_process_tree_with_parent(pid, std::process::id());
        }
        *self.master.lock().unwrap_or_else(|p| p.into_inner()) = None;
    }
}

fn build_command(
    working_dir: &str,
    command: Option<&str>,
    env: &HashMap<String, String>,
    unset_env: &[String],
    exclude_desktop_env: bool,
    pane_name: &str,
) -> (CommandBuilder, String) {
    let (mut cmd, initial_cmd) = match command.map(str::trim).filter(|c| !c.is_empty()) {
        Some(cmd_str) => {
            let mut b = CommandBuilder::new("/bin/sh");
            b.arg("-c");
            b.arg(cmd_str);
            let label = cmd_str
                .split_whitespace()
                .next()
                .and_then(|tok| Path::new(tok).file_name())
                .map(|n| n.to_string_lossy().into_owned())
                .unwrap_or_else(|| "sh".to_string());
            (b, label)
        }
        None => {
            let shell = env
                .get("SHELL")
                .cloned()
                .filter(|s| !s.trim().is_empty())
                .unwrap_or_else(crate::session::environment::user_shell);
            let mut b = CommandBuilder::new(&shell);
            b.arg("-l");
            let label = Path::new(&shell)
                .file_name()
                .map(|n| n.to_string_lossy().into_owned())
                .unwrap_or_else(|| shell.clone());
            (b, label)
        }
    };

    // Strip daemon-internal AOE_*/AGENT_OF_EMPIRES_* vars unless explicitly
    // provided in `env`, and strip host desktop vars for isolated panes
    // (e.g. container terminals, #3075).
    for (k, _) in std::env::vars_os() {
        let Ok(key) = k.into_string() else {
            continue;
        };
        if env.contains_key(&key) {
            continue;
        }
        if key.starts_with("AOE_")
            || key.starts_with("AGENT_OF_EMPIRES_")
            || (exclude_desktop_env
                && (key.starts_with("XDG_") || EXCLUDED_DESKTOP_VARS.contains(&key.as_str())))
        {
            cmd.env_remove(&key);
        }
    }
    if exclude_desktop_env {
        for key in EXCLUDED_DESKTOP_VARS {
            if !env.contains_key(*key) {
                cmd.env_remove(key);
            }
        }
    }
    for key in unset_env {
        cmd.env_remove(key);
    }

    cmd.cwd(working_dir);
    cmd.env("TERM", "xterm-256color");
    cmd.env("COLORTERM", "truecolor");
    for (k, v) in env {
        cmd.env(k, v);
    }
    cmd.env(GATO_MUX_SESSION_ENV, pane_name);
    (cmd, initial_cmd)
}

fn pty_reader_loop(
    pane: Arc<ManagedPane>,
    my_gen: u64,
    mut reader: Box<dyn Read + Send>,
    mut child: Box<dyn portable_pty::Child + Send + Sync>,
) {
    let mut buf = [0u8; 16384];
    loop {
        match reader.read(&mut buf) {
            Ok(0) => break,
            Ok(n) => {
                if pane.generation.load(Ordering::Acquire) != my_gen {
                    break;
                }
                let chunk = &buf[..n];
                pane.last_activity_secs.store(now_secs(), Ordering::Release);
                pane.last_output_ms.store(now_ms(), Ordering::Release);
                pane.output_gen.fetch_add(1, Ordering::Release);

                let (effects, sync_active, alt_screen) = {
                    let mut vt = pane.vt.lock().unwrap_or_else(|p| p.into_inner());
                    let effects = vt.process(chunk);
                    let modes = vt.modes();
                    if pane.handover_buffering.load(Ordering::Acquire) {
                        pane.append_handover_bytes(chunk);
                    }
                    // Broadcast raw bytes while holding `vt` (lock order `vt -> subscribers`)
                    // so `attach_subscriber` / `resync_snapshot` never duplicate or drop bytes.
                    pane.broadcast_raw(chunk);
                    (effects, modes.synchronized_update, modes.alternate_screen)
                };
                pane.set_sync_update_active(sync_active);
                pane.apply_protocol_effects(&effects, alt_screen, None);

                for reply in effects.write_pty {
                    pane.try_write_pty(reply);
                }

                if let Some(clip) = effects.clipboard {
                    pane.broadcast_control(DaemonResp::Clipboard {
                        name: pane.current_name(),
                        text: clip,
                    });
                }
            }
            Err(e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
            Err(_) => break,
        }
    }

    // Reap child exit status after all buffered PTY output has been drained
    // into the VT grid so remain-on-exit always retains the full crash tail.
    let exit_code = child.wait().ok().map(|s| s.exit_code() as i32);

    // Guard against racing with an in-place Respawn that bumped generation.
    if pane.generation.load(Ordering::Acquire) == my_gen {
        {
            // Linearize `dead`/`exit_code` against `attach_subscriber`/`resync_snapshot`.
            let _vt = pane.vt.lock().unwrap_or_else(|p| p.into_inner());
            *pane.exit_code.lock().unwrap_or_else(|p| p.into_inner()) = exit_code;
            pane.dead.store(true, Ordering::Release);
        }
        pane.set_sync_update_active(false);
        *pane.writer_tx.lock().unwrap_or_else(|p| p.into_inner()) = None;
        *pane.master.lock().unwrap_or_else(|p| p.into_inner()) = None;
        // Persist the final drained screen so reopening or restarting restores
        // the exact conversation tail immediately.
        pane.persist_snapshot_blocking(true, 0, Duration::ZERO);
        pane.broadcast_control(DaemonResp::Exited {
            name: pane.current_name(),
            exit_code,
        });
        // Guarantee exit delivery even if a subscriber's bounded queue was full.
        pane.exited_notify.notify_waiters();
    }
}

#[cfg(unix)]
fn resolve_slave_tty(master: &dyn MasterPty) -> Option<String> {
    if let Some(path) = master.tty_name() {
        let s = path.to_string_lossy().into_owned();
        if !s.is_empty() {
            return Some(s);
        }
    }
    let fd = master.as_raw_fd()?;
    #[cfg(target_os = "macos")]
    {
        let mut buf = [0u8; 128];
        let rc = unsafe { libc::ioctl(fd, libc::TIOCPTYGNAME as libc::c_ulong, buf.as_mut_ptr()) };
        if rc == 0 {
            let nul = buf.iter().position(|&b| b == 0).unwrap_or(buf.len());
            let s = String::from_utf8_lossy(&buf[..nul]).trim().to_string();
            if !s.is_empty() {
                return Some(s);
            }
        }
        None
    }
    #[cfg(target_os = "linux")]
    {
        let mut buf = [0 as libc::c_char; 128];
        let rc = unsafe { libc::ptsname_r(fd, buf.as_mut_ptr(), buf.len()) };
        if rc == 0 {
            let cstr = unsafe { std::ffi::CStr::from_ptr(buf.as_ptr()) };
            let s = cstr.to_string_lossy().trim().to_string();
            if !s.is_empty() {
                return Some(s);
            }
        }
        None
    }
    #[cfg(not(any(target_os = "macos", target_os = "linux")))]
    {
        let _ = fd;
        None
    }
}

#[cfg(target_os = "macos")]
fn process_name_for_pid(pid: u32) -> Option<String> {
    extern "C" {
        fn proc_name(pid: libc::c_int, buffer: *mut libc::c_void, buffersize: u32) -> libc::c_int;
    }
    let mut buf = [0u8; 256];
    let len = unsafe {
        proc_name(
            pid as libc::c_int,
            buf.as_mut_ptr().cast(),
            buf.len() as u32,
        )
    };
    if len <= 0 {
        return None;
    }
    let end = (len as usize).min(buf.len());
    let raw = &buf[..end];
    let nul = raw.iter().position(|&b| b == 0).unwrap_or(raw.len());
    let s = String::from_utf8_lossy(&raw[..nul]).trim().to_string();
    (!s.is_empty()).then_some(s)
}

#[cfg(target_os = "linux")]
fn process_name_for_pid(pid: u32) -> Option<String> {
    let raw = std::fs::read_to_string(format!("/proc/{pid}/comm")).ok()?;
    let trimmed = raw.trim();
    (!trimmed.is_empty()).then(|| trimmed.to_string())
}

#[cfg(not(any(target_os = "macos", target_os = "linux")))]
fn process_name_for_pid(_pid: u32) -> Option<String> {
    None
}

struct DaemonState {
    panes: RwLock<HashMap<String, Arc<ManagedPane>>>,
    next_sub_id: AtomicU64,
    vt_mode: VtEngineMode,
    snapshot_dir: Option<PathBuf>,
    idle_snapshot_quiet_ms: i64,
    idle_snapshot_min_interval: Duration,
    idle_snapshot_poll_interval: Duration,
    shutdown_tx: Mutex<Option<oneshot::Sender<()>>>,
}

impl DaemonState {
    fn new(vt_mode: VtEngineMode, shutdown_tx: oneshot::Sender<()>) -> Self {
        Self {
            panes: RwLock::new(HashMap::new()),
            next_sub_id: AtomicU64::new(1),
            vt_mode,
            snapshot_dir: None,
            idle_snapshot_quiet_ms: IDLE_SNAPSHOT_QUIET_MS,
            idle_snapshot_min_interval: IDLE_SNAPSHOT_MIN_INTERVAL,
            idle_snapshot_poll_interval: IDLE_SNAPSHOT_POLL_INTERVAL,
            shutdown_tx: Mutex::new(Some(shutdown_tx)),
        }
    }

    fn get_pane(&self, name: &str) -> Option<Arc<ManagedPane>> {
        self.panes
            .read()
            .unwrap_or_else(|p| p.into_inner())
            .get(name)
            .cloned()
    }

    fn trigger_shutdown(&self) {
        if let Some(tx) = self
            .shutdown_tx
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .take()
        {
            let _ = tx.send(());
        }
    }

    async fn persist_idle_snapshots(&self) {
        let panes: Vec<Arc<ManagedPane>> = {
            let map = self.panes.read().unwrap_or_else(|p| p.into_inner());
            map.values().cloned().collect()
        };
        if panes.is_empty() {
            return;
        }
        let quiet_ms = self.idle_snapshot_quiet_ms;
        let min_interval = self.idle_snapshot_min_interval;
        let _ = tokio::task::spawn_blocking(move || {
            for pane in panes {
                pane.persist_snapshot_blocking(false, quiet_ms, min_interval);
            }
        })
        .await;
    }

    /// Freeze/buffer all managed panes and build a serializable [`HandoverState`]
    /// snapshot, optionally writing it atomically to `output_path`.
    fn prepare_handover(&self, output_path: Option<&Path>) -> Result<HandoverState> {
        let mut entries: Vec<(String, Arc<ManagedPane>)> = {
            let map = self.panes.read().unwrap_or_else(|p| p.into_inner());
            map.iter()
                .map(|(k, v)| (k.clone(), Arc::clone(v)))
                .collect()
        };
        entries.sort_by(|a, b| a.0.cmp(&b.0));

        let panes: Vec<HandoverPaneState> = entries
            .into_iter()
            .map(|(_, pane)| pane.capture_handover_state())
            .collect();

        let handover = HandoverState {
            schema_version: HANDOVER_SCHEMA_VERSION,
            daemon_pid: std::process::id(),
            created_at_ms: now_ms(),
            vt_backend: active_vt_backend_name(self.vt_mode).to_string(),
            panes,
        };
        if let Some(path) = output_path {
            handover.write_to_path(path)?;
        }
        Ok(handover)
    }

    /// Restore preserved pane metadata and VT snapshots from a serialized
    /// [`HandoverState`] into this daemon's pane registry (skipping any names
    /// that already exist). Returns the number of restored panes.
    fn restore_handover(&self, handover: HandoverState) -> usize {
        let mut map = self.panes.write().unwrap_or_else(|p| p.into_inner());
        let mut restored = 0usize;
        for saved in handover.panes {
            let name = saved.meta.name.clone();
            if name.is_empty() || map.contains_key(&name) {
                continue;
            }
            let pane = Arc::new(ManagedPane::from_handover_state(
                saved,
                self.vt_mode,
                self.snapshot_dir.clone(),
            ));
            map.insert(name, pane);
            restored += 1;
        }
        restored
    }

    async fn kill_all_panes(&self) {
        let panes: Vec<Arc<ManagedPane>> = {
            let mut map = self.panes.write().unwrap_or_else(|p| p.into_inner());
            map.drain().map(|(_, p)| p).collect()
        };
        if panes.is_empty() {
            return;
        }
        for pane in &panes {
            pane.killed.store(true, Ordering::Release);
        }
        let _ = tokio::task::spawn_blocking(move || {
            for pane in panes {
                pane.mark_killed_and_terminate_blocking();
            }
        })
        .await;
    }
}

struct SocketCleanupGuard {
    socket_path: PathBuf,
    pid_path: PathBuf,
    _lock_file: std::fs::File,
}

impl Drop for SocketCleanupGuard {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.socket_path);
        let _ = std::fs::remove_file(&self.pid_path);
    }
}

/// Ignore `SIGHUP` and `SIGPIPE` so closing the launching terminal or a client
/// socket drop never terminates the daemon or its managed sessions.
#[cfg(unix)]
fn install_daemon_signal_guards() {
    use nix::sys::signal::{signal, SigHandler, Signal};
    unsafe {
        let _ = signal(Signal::SIGHUP, SigHandler::SigIgn);
        let _ = signal(Signal::SIGPIPE, SigHandler::SigIgn);
    }
}

#[cfg(not(unix))]
fn install_daemon_signal_guards() {}

/// Run the persistent mux daemon (`gato __muxd`) synchronously.
///
/// Safe to call whether or not a Tokio runtime is already active on the
/// calling thread.
pub fn run_daemon(socket_override: Option<PathBuf>) -> Result<()> {
    if tokio::runtime::Handle::try_current().is_ok() {
        let handle = std::thread::Builder::new()
            .name("gato-muxd-main".to_string())
            .spawn(move || {
                let rt = tokio::runtime::Builder::new_multi_thread()
                    .enable_all()
                    .build()
                    .context("create mux daemon tokio runtime")?;
                rt.block_on(run_daemon_async(socket_override))
            })
            .context("spawn mux daemon thread")?;
        handle
            .join()
            .map_err(|_| anyhow::anyhow!("mux daemon thread panicked"))?
    } else {
        let rt = tokio::runtime::Builder::new_multi_thread()
            .enable_all()
            .build()
            .context("create mux daemon tokio runtime")?;
        rt.block_on(run_daemon_async(socket_override))
    }
}

/// Async entry point for `gato __muxd [--socket <path>]`.
pub async fn run_daemon_async(socket_override: Option<PathBuf>) -> Result<()> {
    install_daemon_signal_guards();

    let sock_path = socket_override.unwrap_or_else(socket_path);
    if let Some(parent) = sock_path.parent() {
        if !parent.as_os_str().is_empty() && !parent.exists() {
            std::fs::create_dir_all(parent)
                .with_context(|| format!("create mux socket dir {}", parent.display()))?;
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt;
                let _ = std::fs::set_permissions(parent, std::fs::Permissions::from_mode(0o700));
            }
        }
    }

    let lock_path = lock_path_for(&sock_path);
    let lock_file = std::fs::OpenOptions::new()
        .create(true)
        .read(true)
        .write(true)
        .truncate(false)
        .open(&lock_path)
        .with_context(|| format!("open mux lockfile {}", lock_path.display()))?;

    if lock_file.try_lock_exclusive().is_err() {
        tracing::debug!(
            target: "mux.daemon",
            socket = %sock_path.display(),
            "another mux daemon already holds lock; exiting cleanly"
        );
        return Ok(());
    }

    // Safe to remove stale socket because we hold the exclusive flock.
    let _ = std::fs::remove_file(&sock_path);

    // Restrict umask to 0177 around `bind(2)` so the socket inode is created
    // `0600` atomically with zero world-accessible race window (even in `/tmp`).
    #[cfg(unix)]
    struct UmaskGuard(libc::mode_t);
    #[cfg(unix)]
    impl Drop for UmaskGuard {
        fn drop(&mut self) {
            // SAFETY: Restoring previous process umask during single-listener daemon startup.
            unsafe {
                libc::umask(self.0);
            }
        }
    }
    #[cfg(unix)]
    let _umask_guard = UmaskGuard(unsafe { libc::umask(0o177) });

    let std_listener = std::os::unix::net::UnixListener::bind(&sock_path)
        .with_context(|| format!("bind mux socket {}", sock_path.display()))?;
    #[cfg(unix)]
    drop(_umask_guard);
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&sock_path, std::fs::Permissions::from_mode(0o600))
            .with_context(|| format!("chmod 0600 {}", sock_path.display()))?;
    }
    std_listener
        .set_nonblocking(true)
        .context("set mux listener nonblocking")?;
    let listener = UnixListener::from_std(std_listener).context("wrap tokio UnixListener")?;

    let pid_path = pid_path_for(&sock_path);
    let _ = std::fs::write(&pid_path, format!("{}\n", std::process::id()));

    let _cleanup = SocketCleanupGuard {
        socket_path: sock_path.clone(),
        pid_path,
        _lock_file: lock_file,
    };

    let vt_mode = super::active_vt_engine();
    tracing::info!(
        target: "mux.daemon",
        pid = std::process::id(),
        socket = %sock_path.display(),
        vt_backend = active_vt_backend_name(vt_mode),
        "gato __muxd listening"
    );

    serve_listener_with_handover(
        listener,
        vt_mode,
        true,
        Some(&handover_path_for(&sock_path)),
    )
    .await
}

/// Compute the default handover snapshot file path alongside a mux socket.
pub fn handover_path_for(socket: &Path) -> PathBuf {
    let mut os = socket.as_os_str().to_os_string();
    os.push(".handover.json");
    PathBuf::from(os)
}

/// Request a running `gato __muxd` daemon on `socket` to freeze/buffer active
/// panes and produce a serializable [`HandoverState`] snapshot (optionally
/// persisted atomically to `output_path`).
pub fn prepare_handover(socket: &Path, output_path: Option<&Path>) -> Result<HandoverState> {
    let mut client = super::client::MuxClient::connect_existing(socket)?;
    let path_str = output_path.map(|p| p.to_string_lossy().into_owned());
    client.prepare_handover(path_str)
}

async fn serve_listener_with_handover(
    listener: UnixListener,
    vt_mode: VtEngineMode,
    handle_signals: bool,
    handover_file: Option<&Path>,
) -> Result<()> {
    let (shutdown_tx, shutdown_rx) = oneshot::channel::<()>();
    let state = Arc::new(DaemonState::new(vt_mode, shutdown_tx));
    if let Some(path) = handover_file {
        if path.exists() {
            match HandoverState::read_from_path(path) {
                Ok(handover) => {
                    let count = state.restore_handover(handover);
                    tracing::info!(
                        target: "mux.daemon",
                        path = %path.display(),
                        restored_panes = count,
                        "restored mux handover snapshot"
                    );
                    let _ = std::fs::remove_file(path);
                }
                Err(e) => {
                    tracing::warn!(
                        target: "mux.daemon",
                        path = %path.display(),
                        error = %e,
                        "failed to load mux handover snapshot; starting fresh"
                    );
                }
            }
        }
    }
    serve_listener_with_state(listener, state, shutdown_rx, handle_signals).await
}

async fn wait_termination_signal(enabled: bool) {
    if !enabled {
        std::future::pending::<()>().await;
        return;
    }
    #[cfg(unix)]
    {
        use tokio::signal::unix::{signal, SignalKind};
        let mut sigterm = signal(SignalKind::terminate()).ok();
        let mut sigint = signal(SignalKind::interrupt()).ok();
        match (sigterm.as_mut(), sigint.as_mut()) {
            (Some(t), Some(i)) => {
                tokio::select! {
                    _ = t.recv() => {}
                    _ = i.recv() => {}
                }
            }
            (Some(t), None) => {
                let _ = t.recv().await;
            }
            (None, Some(i)) => {
                let _ = i.recv().await;
            }
            (None, None) => std::future::pending::<()>().await,
        }
    }
    #[cfg(not(unix))]
    {
        let _ = tokio::signal::ctrl_c().await;
    }
}

async fn serve_listener_with_state(
    listener: UnixListener,
    state: Arc<DaemonState>,
    mut shutdown_rx: oneshot::Receiver<()>,
    handle_signals: bool,
) -> Result<()> {
    let term_fut = wait_termination_signal(handle_signals);
    tokio::pin!(term_fut);

    let mut idle_snapshot_tick = tokio::time::interval(state.idle_snapshot_poll_interval);
    idle_snapshot_tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
    // Consume immediate first tick so idle sweep runs after one full interval.
    idle_snapshot_tick.tick().await;

    loop {
        tokio::select! {
            accept_res = listener.accept() => {
                match accept_res {
                    Ok((stream, _addr)) => {
                        let st = Arc::clone(&state);
                        tokio::spawn(async move {
                            if let Err(e) = handle_connection(stream, st).await {
                                tracing::debug!(target: "mux.daemon", error = %e, "client connection ended");
                            }
                        });
                    }
                    Err(e) => {
                        tracing::warn!(target: "mux.daemon", error = %e, "accept error on mux socket");
                        tokio::time::sleep(Duration::from_millis(20)).await;
                    }
                }
            }
            _ = idle_snapshot_tick.tick() => {
                state.persist_idle_snapshots().await;
            }
            _ = &mut shutdown_rx => {
                tracing::info!(target: "mux.daemon", "shutdown requested; terminating managed panes");
                break;
            }
            _ = &mut term_fut => {
                tracing::info!(target: "mux.daemon", "termination signal received; terminating managed panes");
                break;
            }
        }
    }

    state.kill_all_panes().await;
    Ok(())
}

/// Cancel-safe async reader for length-prefixed mux wire frames.
struct AsyncFrameReader {
    buf: BytesMut,
}

impl AsyncFrameReader {
    fn new() -> Self {
        Self {
            buf: BytesMut::with_capacity(8192),
        }
    }

    /// Read the next `(tag, payload)` frame. Safe to use inside `tokio::select!`
    /// because `read_buf` preserves partial reads across cancellations.
    async fn next_frame<R: AsyncRead + Unpin>(
        &mut self,
        reader: &mut R,
    ) -> Result<Option<(u8, Vec<u8>)>> {
        loop {
            if self.buf.len() >= 4 {
                let len = u32::from_be_bytes([self.buf[0], self.buf[1], self.buf[2], self.buf[3]])
                    as usize;
                if len == 0 {
                    bail!("zero-length mux wire frame");
                }
                if len > MAX_FRAME_LEN {
                    bail!("mux frame length {} exceeds maximum {}", len, MAX_FRAME_LEN);
                }
                if self.buf.len() >= 4 + len {
                    let tag = self.buf[4];
                    if tag != FRAME_CONTROL && tag != FRAME_RAW {
                        bail!("unknown mux frame tag: 0x{:02x}", tag);
                    }
                    let payload = self.buf[5..4 + len].to_vec();
                    self.buf.advance(4 + len);
                    if self.buf.is_empty() && self.buf.capacity() > 64 * 1024 {
                        self.buf = BytesMut::with_capacity(8192);
                    }
                    return Ok(Some((tag, payload)));
                }
            }
            let n = reader
                .read_buf(&mut self.buf)
                .await
                .context("read client frame")?;
            if n == 0 {
                if self.buf.is_empty() {
                    return Ok(None);
                }
                bail!(
                    "unexpected EOF mid-frame ({} trailing bytes)",
                    self.buf.len()
                );
            }
        }
    }
}

async fn write_frame_async<W: AsyncWrite + Unpin>(
    writer: &mut W,
    tag: u8,
    payload: &[u8],
) -> Result<()> {
    let body_len = payload
        .len()
        .checked_add(1)
        .context("mux frame length overflow")?;
    if body_len > MAX_FRAME_LEN {
        bail!(
            "mux frame too large: {} bytes (max {})",
            body_len,
            MAX_FRAME_LEN
        );
    }
    let len_bytes = (body_len as u32).to_be_bytes();
    let header = [len_bytes[0], len_bytes[1], len_bytes[2], len_bytes[3], tag];
    let mut head: &[u8] = &header;
    let mut body: &[u8] = payload;
    while !head.is_empty() || !body.is_empty() {
        let written = if head.is_empty() {
            writer.write(body).await
        } else if body.is_empty() {
            writer.write(head).await
        } else {
            let bufs = [IoSlice::new(head), IoSlice::new(body)];
            writer.write_vectored(&bufs).await
        }
        .context("write mux frame")?;
        if written == 0 {
            bail!("unexpected write zero on mux socket");
        }
        if written >= head.len() {
            let rem = written - head.len();
            head = &[];
            body = &body[rem..];
        } else {
            head = &head[written..];
        }
    }
    writer.flush().await.context("flush mux frame")
}

async fn send_control<W: AsyncWrite + Unpin>(writer: &mut W, resp: &DaemonResp) -> Result<()> {
    let json = serde_json::to_vec(resp).context("serialize mux control response")?;
    write_frame_async(writer, FRAME_CONTROL, &json)
        .await
        .context("send control")
}

async fn send_raw<W: AsyncWrite + Unpin>(writer: &mut W, data: &[u8]) -> Result<()> {
    write_frame_async(writer, FRAME_RAW, data)
        .await
        .context("send raw")
}

async fn handle_connection(stream: UnixStream, state: Arc<DaemonState>) -> Result<()> {
    let (mut reader, mut writer) = stream.into_split();
    let mut frame_reader = AsyncFrameReader::new();

    while let Some((tag, payload)) = frame_reader.next_frame(&mut reader).await? {
        if tag != FRAME_CONTROL {
            send_control(
                &mut writer,
                &DaemonResp::Err {
                    message: "raw PTY frames are only valid while attached".to_string(),
                },
            )
            .await?;
            continue;
        }

        let req: ClientReq = match decode_control(&payload) {
            Ok(r) => r,
            Err(e) => {
                send_control(
                    &mut writer,
                    &DaemonResp::Err {
                        message: format!("invalid request: {e}"),
                    },
                )
                .await?;
                continue;
            }
        };

        match req {
            ClientReq::Attach {
                name,
                role,
                cols,
                rows,
                want_snapshot,
            } => {
                handle_attached_session(
                    &mut frame_reader,
                    &mut reader,
                    &mut writer,
                    &state,
                    &name,
                    role,
                    cols,
                    rows,
                    want_snapshot,
                )
                .await?;
            }
            ClientReq::Detach => {
                send_control(&mut writer, &DaemonResp::Ok).await?;
            }
            other => {
                let is_shutdown = matches!(other, ClientReq::Shutdown);
                let resp = dispatch_rpc(&state, other).await;
                send_control(&mut writer, &resp).await?;
                if is_shutdown {
                    state.trigger_shutdown();
                    break;
                }
            }
        }
    }

    Ok(())
}

struct SubGuard {
    pane: Arc<ManagedPane>,
    sub_id: u64,
}

impl Drop for SubGuard {
    fn drop(&mut self) {
        self.pane.remove_subscriber(self.sub_id);
    }
}

#[allow(clippy::too_many_arguments)]
async fn handle_attached_session<R: AsyncRead + Unpin, W: AsyncWrite + Unpin>(
    frame_reader: &mut AsyncFrameReader,
    reader: &mut R,
    writer: &mut W,
    state: &Arc<DaemonState>,
    name: &str,
    role: ClientRole,
    cols: u16,
    rows: u16,
    want_snapshot: bool,
) -> Result<()> {
    let Some(pane) = state.get_pane(name) else {
        send_control(
            writer,
            &DaemonResp::Err {
                message: format!("session not found: {name}"),
            },
        )
        .await?;
        return Ok(());
    };

    // Atomically resize (if requested), capture initial Snapshot (if requested),
    // and subscribe under `vt -> subscribers` so no live bytes are duplicated or
    // dropped between snapshot and `FRAME_RAW` streaming.
    let sub_id = state.next_sub_id.fetch_add(1, Ordering::Relaxed);
    let p = Arc::clone(&pane);
    let (mut sub_rx, lagged, initial_snap, mut sent_exit_gen) =
        tokio::task::spawn_blocking(move || {
            p.attach_subscriber(sub_id, role, want_snapshot, cols, rows)
        })
        .await
        .context("attach_subscriber task panicked")??;
    let _guard = SubGuard {
        pane: Arc::clone(&pane),
        sub_id,
    };

    if let Some(snap) = initial_snap {
        send_control(writer, &snap).await?;
    } else {
        send_control(writer, &DaemonResp::Ok).await?;
    }

    loop {
        // If a preview subscriber lagged behind an output burst, atomically
        // discard torn queued raw fragments and build a clean authoritative
        // Snapshot resync under `vt` lock.
        if want_snapshot && lagged.load(Ordering::Acquire) {
            let p = Arc::clone(&pane);
            let lagged_clone = Arc::clone(&lagged);
            let mut rx_moved = sub_rx;
            let (snap, rx_back, snap_exit_gen) = tokio::task::spawn_blocking(move || {
                let (snap, exit_gen) = p.resync_snapshot(&mut rx_moved, &lagged_clone);
                (snap, rx_moved, exit_gen)
            })
            .await
            .context("resync snapshot task panicked")?;
            sub_rx = rx_back;
            if snap_exit_gen != 0 {
                sent_exit_gen = snap_exit_gen;
            }
            send_control(writer, &snap).await?;
        }

        // Register the exit waiter BEFORE checking `pane.dead` so an exit
        // occurring while `sub_rx` is full (or between iterations) can never
        // be missed. Also delivers `Exited` to `want_snapshot: false` clients
        // attaching to an already-dead pane.
        let exit_notified = pane.exited_notify.notified();
        tokio::pin!(exit_notified);
        exit_notified.as_mut().enable();

        if pane.dead.load(Ordering::Acquire) {
            let cur_gen = pane.generation.load(Ordering::Acquire);
            if cur_gen != 0 && sent_exit_gen != cur_gen {
                // Flush any already-queued output ahead of the Exited frame so
                // clients always observe final crash output before Exited.
                while let Ok(msg) = sub_rx.try_recv() {
                    match msg {
                        SubscriberMsg::Raw(bytes) => {
                            send_raw(writer, &bytes).await?;
                        }
                        SubscriberMsg::Control(resp) => {
                            if matches!(resp, DaemonResp::Exited { .. }) {
                                if sent_exit_gen == cur_gen {
                                    continue;
                                }
                                sent_exit_gen = cur_gen;
                            }
                            send_control(writer, &resp).await?;
                        }
                    }
                }
                if sent_exit_gen != cur_gen {
                    sent_exit_gen = cur_gen;
                    let exit_code = *pane.exit_code.lock().unwrap_or_else(|p| p.into_inner());
                    send_control(
                        writer,
                        &DaemonResp::Exited {
                            name: pane.current_name(),
                            exit_code,
                        },
                    )
                    .await?;
                }
                continue;
            }
        }

        tokio::select! {
            maybe_out = sub_rx.recv() => {
                match maybe_out {
                    Some(SubscriberMsg::Raw(bytes)) => {
                        send_raw(writer, &bytes).await?;
                    }
                    Some(SubscriberMsg::Control(resp)) => {
                        if matches!(resp, DaemonResp::Exited { .. }) {
                            let cur_gen = pane.generation.load(Ordering::Acquire);
                            if sent_exit_gen == cur_gen {
                                continue;
                            }
                            sent_exit_gen = cur_gen;
                        }
                        send_control(writer, &resp).await?;
                    }
                    None => break,
                }
            }
            _ = &mut exit_notified => {
                // Loop back around to drain any remaining output and emit Exited
                // via the unified check above.
            }
            maybe_in = frame_reader.next_frame(reader) => {
                let Some((tag, payload)) = maybe_in? else {
                    break;
                };
                match tag {
                    FRAME_RAW => {
                        let _ = pane.write_pty_async(payload).await;
                    }
                    FRAME_CONTROL => {
                        let req: ClientReq = match decode_control(&payload) {
                            Ok(r) => r,
                            Err(e) => {
                                send_control(
                                    writer,
                                    &DaemonResp::Err {
                                        message: format!("invalid control while attached: {e}"),
                                    },
                                )
                                .await?;
                                continue;
                            }
                        };
                        match req {
                            ClientReq::Detach => {
                                send_control(writer, &DaemonResp::Ok).await?;
                                break;
                            }
                            ClientReq::Resize {
                                cols,
                                rows,
                                role: req_role,
                                owner,
                                ..
                            } => {
                                let p = Arc::clone(&pane);
                                let _ = tokio::task::spawn_blocking(move || {
                                    p.resize_arbitrated(cols, rows, req_role, owner.as_deref())
                                })
                                .await;
                                send_control(writer, &DaemonResp::Ok).await?;
                            }
                            other => {
                                let is_shutdown = matches!(other, ClientReq::Shutdown);
                                let resp = dispatch_rpc(state, other).await;
                                send_control(writer, &resp).await?;
                                if is_shutdown {
                                    state.trigger_shutdown();
                                    break;
                                }
                            }
                        }
                    }
                    _ => {}
                }
            }
        }
    }

    Ok(())
}

async fn dispatch_rpc(state: &Arc<DaemonState>, req: ClientReq) -> DaemonResp {
    match req {
        ClientReq::Ping => {
            let pane_count = state.panes.read().unwrap_or_else(|p| p.into_inner()).len();
            DaemonResp::Pong {
                pid: std::process::id(),
                vt_backend: active_vt_backend_name(state.vt_mode).to_string(),
                ghostty_lib: probe_ghostty_vt_library(),
                pane_count,
            }
        }
        ClientReq::Shutdown => DaemonResp::Ok,
        ClientReq::Spawn(spawn_req) => handle_spawn(state, spawn_req).await,
        ClientReq::Respawn {
            name,
            working_dir,
            command,
            env,
        } => handle_respawn(state, &name, &working_dir, command.as_deref(), &env).await,
        ClientReq::Kill { name } => handle_kill(state, &name).await,
        ClientReq::KillAll { prefix } => handle_kill_all(state, &prefix).await,
        ClientReq::Rename { old_name, new_name } => handle_rename(state, &old_name, &new_name),
        ClientReq::List => {
            let mut names: Vec<String> = state
                .panes
                .read()
                .unwrap_or_else(|p| p.into_inner())
                .keys()
                .cloned()
                .collect();
            names.sort();
            DaemonResp::Sessions(names)
        }
        ClientReq::Metadata { names } => {
            let panes: Vec<Arc<ManagedPane>> = {
                let map = state.panes.read().unwrap_or_else(|p| p.into_inner());
                match names {
                    Some(filter) => filter.iter().filter_map(|n| map.get(n).cloned()).collect(),
                    None => {
                        let mut entries: Vec<(&String, &Arc<ManagedPane>)> = map.iter().collect();
                        entries.sort_by_key(|(k, _)| *k);
                        entries.into_iter().map(|(_, v)| Arc::clone(v)).collect()
                    }
                }
            };
            match tokio::task::spawn_blocking(move || {
                panes.iter().map(|p| p.metadata()).collect::<Vec<_>>()
            })
            .await
            {
                Ok(metas) => DaemonResp::MetadataBatch(metas),
                Err(e) => DaemonResp::Err {
                    message: format!("metadata task failed: {e}"),
                },
            }
        }
        ClientReq::Capture {
            name,
            lines,
            format,
            include_scrollback,
        } => match state.get_pane(&name) {
            Some(pane) => {
                match tokio::task::spawn_blocking(move || {
                    pane.capture(lines, format, include_scrollback)
                })
                .await
                {
                    Ok(resp) => resp,
                    Err(e) => DaemonResp::Err {
                        message: format!("capture task failed: {e}"),
                    },
                }
            }
            None => DaemonResp::Err {
                message: format!("session not found: {name}"),
            },
        },
        ClientReq::SendBytes { name, data } => match state.get_pane(&name) {
            Some(pane) => match pane.write_pty_async(data).await {
                Ok(()) => DaemonResp::Ok,
                Err(e) => DaemonResp::Err {
                    message: e.to_string(),
                },
            },
            None => DaemonResp::Err {
                message: format!("session not found: {name}"),
            },
        },
        ClientReq::Paste {
            name,
            text,
            delay_enter_ms,
        } => handle_paste(state, &name, &text, delay_enter_ms).await,
        ClientReq::SendKeys {
            name,
            tokens,
            literal,
            enter_delay_ms,
        } => handle_send_keys(state, &name, &tokens, literal, enter_delay_ms).await,
        ClientReq::Resize {
            name,
            cols,
            rows,
            role,
            owner,
        } => match state.get_pane(&name) {
            Some(pane) => {
                match tokio::task::spawn_blocking(move || {
                    pane.resize_arbitrated(cols, rows, role, owner.as_deref())
                })
                .await
                {
                    Ok(Ok(_)) => DaemonResp::Ok,
                    Ok(Err(e)) => DaemonResp::Err {
                        message: e.to_string(),
                    },
                    Err(e) => DaemonResp::Err {
                        message: format!("resize task failed: {e}"),
                    },
                }
            }
            None => DaemonResp::Err {
                message: format!("session not found: {name}"),
            },
        },
        ClientReq::SetEnv { name, key, value } => match state.get_pane(&name) {
            Some(pane) => {
                let mut map = pane.hidden_env.lock().unwrap_or_else(|p| p.into_inner());
                match value {
                    Some(v) => {
                        map.insert(key, v);
                    }
                    None => {
                        map.remove(&key);
                    }
                }
                DaemonResp::Ok
            }
            None => DaemonResp::Err {
                message: format!("session not found: {name}"),
            },
        },
        ClientReq::GetEnv { name, key } => match state.get_pane(&name) {
            Some(pane) => {
                let val = pane
                    .hidden_env
                    .lock()
                    .unwrap_or_else(|p| p.into_inner())
                    .get(&key)
                    .cloned();
                DaemonResp::EnvValue(val)
            }
            None => DaemonResp::Err {
                message: format!("session not found: {name}"),
            },
        },
        ClientReq::SetOption { name, key, value } => match state.get_pane(&name) {
            Some(pane) => {
                let mut map = pane.options.lock().unwrap_or_else(|p| p.into_inner());
                match value {
                    Some(v) => {
                        map.insert(key, v);
                    }
                    None => {
                        map.remove(&key);
                    }
                }
                DaemonResp::Ok
            }
            None => DaemonResp::Err {
                message: format!("session not found: {name}"),
            },
        },
        ClientReq::GetOption { name, key } => match state.get_pane(&name) {
            Some(pane) => {
                let val = pane
                    .options
                    .lock()
                    .unwrap_or_else(|p| p.into_inner())
                    .get(&key)
                    .cloned();
                DaemonResp::OptionValue(val)
            }
            None => DaemonResp::Err {
                message: format!("session not found: {name}"),
            },
        },
        ClientReq::Attach { .. } | ClientReq::Detach => DaemonResp::Ok,
        ClientReq::ResetTerminal { name } => match state.get_pane(&name) {
            Some(pane) => {
                match tokio::task::spawn_blocking(move || {
                    pane.reset_terminal();
                })
                .await
                {
                    Ok(()) => DaemonResp::Ok,
                    Err(e) => DaemonResp::Err {
                        message: format!("reset_terminal task failed: {e}"),
                    },
                }
            }
            None => DaemonResp::Err {
                message: format!("session not found: {name}"),
            },
        },
        ClientReq::PrepareHandover { output_path } => {
            let st = Arc::clone(state);
            let path_opt = output_path.map(PathBuf::from);
            match tokio::task::spawn_blocking(move || st.prepare_handover(path_opt.as_deref()))
                .await
            {
                Ok(Ok(handover)) => DaemonResp::HandoverPrepared(handover),
                Ok(Err(e)) => DaemonResp::Err {
                    message: format!("prepare_handover failed: {e}"),
                },
                Err(e) => DaemonResp::Err {
                    message: format!("prepare_handover task failed: {e}"),
                },
            }
        }
    }
}

async fn handle_spawn(state: &Arc<DaemonState>, req: SpawnRequest) -> DaemonResp {
    let name = req.name.trim().to_string();
    if name.is_empty() {
        return DaemonResp::Err {
            message: "session name cannot be empty".to_string(),
        };
    }

    {
        let map = state.panes.read().unwrap_or_else(|p| p.into_inner());
        if map.contains_key(&name) {
            return DaemonResp::Err {
                message: format!("duplicate session: {name}"),
            };
        }
    }

    let scrollback = req
        .scrollback_lines
        .unwrap_or_else(configured_scrollback_lines);
    let pane = Arc::new(ManagedPane::new_shell_state(
        name.clone(),
        req.cols,
        req.rows,
        scrollback,
        state.vt_mode,
        state.snapshot_dir.clone(),
    ));

    let p = Arc::clone(&pane);
    let spawn_res = tokio::task::spawn_blocking(move || {
        p.spawn_process(
            &req.working_dir,
            req.command.as_deref(),
            &req.env,
            &req.unset_env,
            req.exclude_desktop_env,
            false,
        )
    })
    .await;

    match spawn_res {
        Ok(Ok(())) => {}
        Ok(Err(e)) => {
            return DaemonResp::Err {
                message: e.to_string(),
            };
        }
        Err(e) => {
            return DaemonResp::Err {
                message: format!("spawn task failed: {e}"),
            };
        }
    }

    let mut map = state.panes.write().unwrap_or_else(|p| p.into_inner());
    if map.contains_key(&name) {
        let orphan = pane;
        orphan.killed.store(true, Ordering::Release);
        std::thread::spawn(move || orphan.mark_killed_and_terminate_blocking());
        return DaemonResp::Err {
            message: format!("duplicate session: {name}"),
        };
    }
    map.insert(name, pane);
    DaemonResp::Ok
}

async fn handle_respawn(
    state: &Arc<DaemonState>,
    name: &str,
    working_dir: &str,
    command: Option<&str>,
    env: &HashMap<String, String>,
) -> DaemonResp {
    let Some(pane) = state.get_pane(name) else {
        return DaemonResp::Err {
            message: format!("session not found: {name}"),
        };
    };

    // Preserve the pane's original launch environment (with any explicit respawn
    // overrides layered on top) so `respawn_dead_pane` matches tmux semantics.
    let mut merged_env = pane
        .spawn_env
        .lock()
        .unwrap_or_else(|p| p.into_inner())
        .clone();
    for (k, v) in env {
        merged_env.insert(k.clone(), v.clone());
    }
    let unset_env = pane
        .spawn_unset_env
        .lock()
        .unwrap_or_else(|p| p.into_inner())
        .clone();
    let exclude_desktop_env = pane.exclude_desktop_env.load(Ordering::Acquire);

    let p = Arc::clone(&pane);
    let wd = working_dir.to_string();
    let cmd_owned = command.map(str::to_string);
    let res = tokio::task::spawn_blocking(move || {
        // Serialize against concurrent `Kill` / `KillAll` / daemon shutdown so
        // respawn can never spawn an orphaned child onto a removed pane.
        let _lifecycle = p.lifecycle_lock.lock().unwrap_or_else(|e| e.into_inner());
        if p.killed.load(Ordering::Acquire) {
            bail!("session not found: {}", p.current_name());
        }
        if !p.dead.load(Ordering::Acquire) {
            p.kill_live_child_blocking();
        }
        p.spawn_process(
            &wd,
            cmd_owned.as_deref(),
            &merged_env,
            &unset_env,
            exclude_desktop_env,
            true,
        )?;
        if p.has_preview_snapshot_subscribers() {
            let snap = p.snapshot();
            p.broadcast_preview_control(snap);
        }
        Ok::<(), anyhow::Error>(())
    })
    .await;

    match res {
        Ok(Ok(())) => DaemonResp::Ok,
        Ok(Err(e)) => DaemonResp::Err {
            message: e.to_string(),
        },
        Err(e) => DaemonResp::Err {
            message: format!("respawn task failed: {e}"),
        },
    }
}

async fn handle_kill(state: &Arc<DaemonState>, name: &str) -> DaemonResp {
    let removed = state
        .panes
        .write()
        .unwrap_or_else(|p| p.into_inner())
        .remove(name);
    if let Some(pane) = removed {
        pane.killed.store(true, Ordering::Release);
        let _ = tokio::task::spawn_blocking(move || {
            pane.mark_killed_and_terminate_blocking();
        })
        .await;
    }
    DaemonResp::Ok
}

async fn handle_kill_all(state: &Arc<DaemonState>, prefix: &str) -> DaemonResp {
    let to_kill: Vec<Arc<ManagedPane>> = {
        let mut map = state.panes.write().unwrap_or_else(|p| p.into_inner());
        let matching_keys: Vec<String> = map
            .keys()
            .filter(|k| prefix.is_empty() || k.starts_with(prefix))
            .cloned()
            .collect();
        matching_keys
            .into_iter()
            .filter_map(|k| map.remove(&k))
            .collect()
    };

    if !to_kill.is_empty() {
        for pane in &to_kill {
            pane.killed.store(true, Ordering::Release);
        }
        let _ = tokio::task::spawn_blocking(move || {
            for pane in to_kill {
                pane.mark_killed_and_terminate_blocking();
            }
        })
        .await;
    }
    DaemonResp::Ok
}

fn handle_rename(state: &Arc<DaemonState>, old_name: &str, new_name: &str) -> DaemonResp {
    let new_trimmed = new_name.trim();
    if new_trimmed.is_empty() {
        return DaemonResp::Err {
            message: "new session name cannot be empty".to_string(),
        };
    }
    if old_name == new_trimmed {
        return DaemonResp::Ok;
    }

    let mut map = state.panes.write().unwrap_or_else(|p| p.into_inner());
    if !map.contains_key(old_name) {
        return DaemonResp::Err {
            message: format!("session not found: {old_name}"),
        };
    }
    if map.contains_key(new_trimmed) {
        return DaemonResp::Err {
            message: format!("session already exists: {new_trimmed}"),
        };
    }
    if let Some(pane) = map.remove(old_name) {
        *pane.name.lock().unwrap_or_else(|p| p.into_inner()) = new_trimmed.to_string();
        map.insert(new_trimmed.to_string(), pane);
    }
    DaemonResp::Ok
}

async fn handle_paste(
    state: &Arc<DaemonState>,
    name: &str,
    text: &str,
    delay_enter_ms: Option<u64>,
) -> DaemonResp {
    let Some(pane) = state.get_pane(name) else {
        return DaemonResp::Err {
            message: format!("session not found: {name}"),
        };
    };

    let bracketed = {
        let vt = pane.vt.lock().unwrap_or_else(|p| p.into_inner());
        vt.modes().bracketed_paste
    };

    // Match tmux paste-buffer line-ending translation (CRLF/LF -> CR).
    let normalized = text.replace("\r\n", "\r").replace('\n', "\r");
    let payload = if bracketed {
        wrap_bracketed_paste(normalized.as_bytes())
    } else {
        normalized.into_bytes()
    };

    if let Err(e) = pane.write_pty_async(payload).await {
        return DaemonResp::Err {
            message: e.to_string(),
        };
    }

    if let Some(delay_ms) = delay_enter_ms {
        if delay_ms > 0 {
            tokio::time::sleep(Duration::from_millis(delay_ms)).await;
        }
        if let Err(e) = pane.write_pty_async(b"\r".to_vec()).await {
            return DaemonResp::Err {
                message: e.to_string(),
            };
        }
    }

    DaemonResp::Ok
}

async fn handle_send_keys(
    state: &Arc<DaemonState>,
    name: &str,
    tokens: &[String],
    literal: bool,
    enter_delay_ms: Option<u64>,
) -> DaemonResp {
    let Some(pane) = state.get_pane(name) else {
        return DaemonResp::Err {
            message: format!("session not found: {name}"),
        };
    };

    let app_cursor = {
        let vt = pane.vt.lock().unwrap_or_else(|p| p.into_inner());
        vt.modes().application_cursor
    };

    let mut payload = Vec::new();
    for tok in tokens {
        payload.extend_from_slice(&encode_tmux_key_or_literal(tok, literal, app_cursor));
    }

    if !payload.is_empty() {
        if let Err(e) = pane.write_pty_async(payload).await {
            return DaemonResp::Err {
                message: e.to_string(),
            };
        }
    }

    if let Some(delay_ms) = enter_delay_ms {
        if delay_ms > 0 {
            tokio::time::sleep(Duration::from_millis(delay_ms)).await;
        }
        if let Err(e) = pane.write_pty_async(b"\r".to_vec()).await {
            return DaemonResp::Err {
                message: e.to_string(),
            };
        }
    }

    DaemonResp::Ok
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::mux::protocol::{
        read_control_sync, read_frame_sync, write_control_sync, write_raw_sync,
    };
    use std::os::unix::net::UnixStream as StdUnixStream;

    struct TestDaemon {
        sock_path: PathBuf,
        state: Arc<DaemonState>,
        _dir: tempfile::TempDir,
        handle: Option<tokio::task::JoinHandle<Result<()>>>,
    }

    impl TestDaemon {
        async fn start() -> Self {
            Self::start_with_snapshot_config(
                None,
                IDLE_SNAPSHOT_QUIET_MS,
                IDLE_SNAPSHOT_MIN_INTERVAL,
                IDLE_SNAPSHOT_POLL_INTERVAL,
            )
            .await
        }

        async fn start_with_snapshot_config(
            snapshot_dir: Option<PathBuf>,
            idle_quiet_ms: i64,
            idle_min_interval: Duration,
            idle_poll_interval: Duration,
        ) -> Self {
            // Keep socket path short (< 96 bytes) for macOS sun_path safety.
            let dir = tempfile::Builder::new()
                .prefix("gmux-")
                .tempdir_in("/tmp")
                .expect("tempdir in /tmp");
            let sock_path = dir.path().join("m.sock");
            let std_listener = std::os::unix::net::UnixListener::bind(&sock_path).expect("bind");
            std_listener.set_nonblocking(true).expect("nonblocking");
            let listener = UnixListener::from_std(std_listener).expect("tokio listener");
            let (shutdown_tx, shutdown_rx) = oneshot::channel();
            let mut daemon_state = DaemonState::new(VtEngineMode::Vt100, shutdown_tx);
            daemon_state.snapshot_dir = snapshot_dir;
            daemon_state.idle_snapshot_quiet_ms = idle_quiet_ms;
            daemon_state.idle_snapshot_min_interval = idle_min_interval;
            daemon_state.idle_snapshot_poll_interval = idle_poll_interval;
            let state = Arc::new(daemon_state);
            let state_bg = Arc::clone(&state);
            let handle = tokio::spawn(async move {
                serve_listener_with_state(listener, state_bg, shutdown_rx, false).await
            });
            Self {
                sock_path,
                state,
                _dir: dir,
                handle: Some(handle),
            }
        }

        fn connect(&self) -> StdUnixStream {
            match StdUnixStream::connect(&self.sock_path) {
                Ok(s) => s,
                Err(e) if e.kind() == std::io::ErrorKind::PermissionDenied => {
                    // Restricted macOS Seatbelt sandboxes block AF_UNIX path connect(2);
                    // pair() exercises the exact same wire framing and handle_connection.
                    let (client, server) = StdUnixStream::pair().expect("socketpair");
                    server.set_nonblocking(true).expect("nonblocking");
                    let server = UnixStream::from_std(server).expect("tokio unix stream");
                    let st = Arc::clone(&self.state);
                    tokio::spawn(async move {
                        let _ = handle_connection(server, st).await;
                    });
                    client
                }
                Err(e) => panic!("connect to {}: {e}", self.sock_path.display()),
            }
        }

        fn rpc(&self, req: &ClientReq) -> DaemonResp {
            let mut stream = self.connect();
            stream
                .set_read_timeout(Some(Duration::from_secs(5)))
                .unwrap();
            stream
                .set_write_timeout(Some(Duration::from_secs(5)))
                .unwrap();
            write_control_sync(&mut stream, req).expect("write req");
            read_control_sync(&mut stream).expect("read resp")
        }

        async fn shutdown(mut self) {
            let _ = self.rpc(&ClientReq::Shutdown);
            if let Some(h) = self.handle.take() {
                let _ = tokio::time::timeout(Duration::from_secs(3), h).await;
            }
        }
    }

    impl Drop for TestDaemon {
        fn drop(&mut self) {
            if let Some(h) = self.handle.take() {
                h.abort();
            }
        }
    }

    fn poll_until<F>(timeout: Duration, mut cond: F) -> bool
    where
        F: FnMut() -> bool,
    {
        let deadline = std::time::Instant::now() + timeout;
        while std::time::Instant::now() < deadline {
            if cond() {
                return true;
            }
            std::thread::sleep(Duration::from_millis(25));
        }
        cond()
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn daemon_lifecycle_spawn_capture_env_options_rename_kill() {
        let daemon = TestDaemon::start().await;

        match daemon.rpc(&ClientReq::Ping) {
            DaemonResp::Pong {
                pid,
                vt_backend,
                pane_count,
                ..
            } => {
                assert_eq!(pid, std::process::id());
                assert!(!vt_backend.is_empty());
                assert_eq!(pane_count, 0);
            }
            other => panic!("expected Pong, got {other:?}"),
        }

        let mut env = HashMap::new();
        env.insert("GATO_TEST_VAR".to_string(), "hello-mux".to_string());
        assert_eq!(
            daemon.rpc(&ClientReq::Spawn(SpawnRequest {
                name: "aoe_test_life_11111111".to_string(),
                working_dir: "/tmp".to_string(),
                command: Some("printf 'READY:%s\\n' \"$GATO_TEST_VAR\"; sleep 30".to_string()),
                env,
                cols: 100,
                rows: 30,
                scrollback_lines: Some(500),
                unset_env: Vec::new(),
                exclude_desktop_env: false,
            })),
            DaemonResp::Ok
        );

        let found_output = poll_until(Duration::from_secs(3), || {
            match daemon.rpc(&ClientReq::Capture {
                name: "aoe_test_life_11111111".to_string(),
                lines: Some(50),
                format: CaptureFormat::Plain,
                include_scrollback: true,
            }) {
                DaemonResp::Captured { text, dead, .. } => {
                    !dead && text.contains("READY:hello-mux")
                }
                _ => false,
            }
        });
        assert!(found_output, "expected pane output to appear in capture");

        // Hidden env & options round-trip.
        assert_eq!(
            daemon.rpc(&ClientReq::SetEnv {
                name: "aoe_test_life_11111111".to_string(),
                key: "AOE_INSTANCE_ID".to_string(),
                value: Some("inst-42".to_string()),
            }),
            DaemonResp::Ok
        );
        assert_eq!(
            daemon.rpc(&ClientReq::GetEnv {
                name: "aoe_test_life_11111111".to_string(),
                key: "AOE_INSTANCE_ID".to_string(),
            }),
            DaemonResp::EnvValue(Some("inst-42".to_string()))
        );
        assert_eq!(
            daemon.rpc(&ClientReq::SetOption {
                name: "aoe_test_life_11111111".to_string(),
                key: "@aoe_title".to_string(),
                value: Some("my-session".to_string()),
            }),
            DaemonResp::Ok
        );
        assert_eq!(
            daemon.rpc(&ClientReq::GetOption {
                name: "aoe_test_life_11111111".to_string(),
                key: "@aoe_title".to_string(),
            }),
            DaemonResp::OptionValue(Some("my-session".to_string()))
        );

        // Metadata reports live PID, slave TTY, and dimensions.
        match daemon.rpc(&ClientReq::Metadata { names: None }) {
            DaemonResp::MetadataBatch(metas) => {
                assert_eq!(metas.len(), 1);
                let m = &metas[0];
                assert_eq!(m.name, "aoe_test_life_11111111");
                assert!(!m.dead);
                assert!(m.pid.is_some());
                assert!(m
                    .slave_tty
                    .as_deref()
                    .is_some_and(|t| t.starts_with("/dev/")));
                assert_eq!((m.cols, m.rows), (100, 30));
            }
            other => panic!("expected MetadataBatch, got {other:?}"),
        }

        // Rename preserves hidden env and live pane.
        assert_eq!(
            daemon.rpc(&ClientReq::Rename {
                old_name: "aoe_test_life_11111111".to_string(),
                new_name: "aoe_test_renamed_11111111".to_string(),
            }),
            DaemonResp::Ok
        );
        assert_eq!(
            daemon.rpc(&ClientReq::List),
            DaemonResp::Sessions(vec!["aoe_test_renamed_11111111".to_string()])
        );
        assert_eq!(
            daemon.rpc(&ClientReq::GetEnv {
                name: "aoe_test_renamed_11111111".to_string(),
                key: "AOE_INSTANCE_ID".to_string(),
            }),
            DaemonResp::EnvValue(Some("inst-42".to_string()))
        );

        // Kill removes pane cleanly.
        assert_eq!(
            daemon.rpc(&ClientReq::Kill {
                name: "aoe_test_renamed_11111111".to_string(),
            }),
            DaemonResp::Ok
        );
        assert_eq!(daemon.rpc(&ClientReq::List), DaemonResp::Sessions(vec![]));

        daemon.shutdown().await;
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn daemon_remain_on_exit_retains_output_and_exit_code_and_respawns() {
        let daemon = TestDaemon::start().await;

        assert_eq!(
            daemon.rpc(&ClientReq::Spawn(SpawnRequest {
                name: "aoe_test_dead_22222222".to_string(),
                working_dir: "/tmp".to_string(),
                command: Some("printf 'FINAL_TRACEBACK\\n'; exit 42".to_string()),
                env: HashMap::new(),
                cols: 80,
                rows: 24,
                scrollback_lines: Some(200),
                unset_env: Vec::new(),
                exclude_desktop_env: false,
            })),
            DaemonResp::Ok
        );

        let became_dead = poll_until(Duration::from_secs(3), || {
            match daemon.rpc(&ClientReq::Metadata {
                names: Some(vec!["aoe_test_dead_22222222".to_string()]),
            }) {
                DaemonResp::MetadataBatch(m) => m
                    .first()
                    .is_some_and(|meta| meta.dead && meta.exit_code == Some(42)),
                _ => false,
            }
        });
        assert!(
            became_dead,
            "pane should stay retained as dead with exit_code=42"
        );

        // Final output is preserved in VT capture after process exit.
        match daemon.rpc(&ClientReq::Capture {
            name: "aoe_test_dead_22222222".to_string(),
            lines: Some(50),
            format: CaptureFormat::Plain,
            include_scrollback: true,
        }) {
            DaemonResp::Captured {
                text,
                dead,
                exit_code,
                ..
            } => {
                assert!(dead);
                assert_eq!(exit_code, Some(42));
                assert!(text.contains("FINAL_TRACEBACK"), "captured text: {text:?}");
            }
            other => panic!("expected Captured, got {other:?}"),
        }

        // Respawn revives the pane in-place with clean VT screen.
        assert_eq!(
            daemon.rpc(&ClientReq::Respawn {
                name: "aoe_test_dead_22222222".to_string(),
                working_dir: "/tmp".to_string(),
                command: Some("printf 'REVIVED_OK\\n'; sleep 30".to_string()),
                env: HashMap::new(),
            }),
            DaemonResp::Ok
        );

        let revived = poll_until(Duration::from_secs(3), || {
            match daemon.rpc(&ClientReq::Capture {
                name: "aoe_test_dead_22222222".to_string(),
                lines: Some(50),
                format: CaptureFormat::Plain,
                include_scrollback: true,
            }) {
                DaemonResp::Captured { text, dead, .. } => {
                    !dead && text.contains("REVIVED_OK") && !text.contains("FINAL_TRACEBACK")
                }
                _ => false,
            }
        });
        assert!(revived, "respawned pane should be live with fresh output");

        daemon.shutdown().await;
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn daemon_attach_stream_paste_and_resize_arbitration() {
        let daemon = TestDaemon::start().await;

        assert_eq!(
            daemon.rpc(&ClientReq::Spawn(SpawnRequest {
                name: "aoe_test_io_33333333".to_string(),
                working_dir: "/tmp".to_string(),
                command: Some("cat".to_string()),
                env: HashMap::new(),
                cols: 80,
                rows: 24,
                scrollback_lines: Some(200),
                unset_env: Vec::new(),
                exclude_desktop_env: false,
            })),
            DaemonResp::Ok
        );

        // Attach a Fullscreen client at 120x40.
        let mut fs_stream = daemon.connect();
        fs_stream
            .set_read_timeout(Some(Duration::from_secs(3)))
            .unwrap();
        write_control_sync(
            &mut fs_stream,
            &ClientReq::Attach {
                name: "aoe_test_io_33333333".to_string(),
                role: ClientRole::Fullscreen,
                cols: 120,
                rows: 40,
                want_snapshot: true,
            },
        )
        .unwrap();
        match read_control_sync::<_, DaemonResp>(&mut fs_stream).unwrap() {
            DaemonResp::Snapshot { cols, rows, .. } => assert_eq!((cols, rows), (120, 40)),
            other => panic!("expected Snapshot, got {other:?}"),
        }

        // A passive Preview resize must NOT shrink the Fullscreen pane.
        assert_eq!(
            daemon.rpc(&ClientReq::Resize {
                name: "aoe_test_io_33333333".to_string(),
                cols: 40,
                rows: 10,
                role: ClientRole::Preview,
                owner: None,
            }),
            DaemonResp::Ok
        );
        match daemon.rpc(&ClientReq::Metadata {
            names: Some(vec!["aoe_test_io_33333333".to_string()]),
        }) {
            DaemonResp::MetadataBatch(m) => {
                assert_eq!((m[0].cols, m[0].rows), (120, 40));
                assert_eq!(m[0].attached_clients, 1);
            }
            other => panic!("expected MetadataBatch, got {other:?}"),
        }

        // Send raw input through attached stream and read echoed FRAME_RAW back.
        write_raw_sync(&mut fs_stream, b"ping-mux\n").unwrap();
        let mut collected = Vec::new();
        let deadline = std::time::Instant::now() + Duration::from_secs(3);
        while std::time::Instant::now() < deadline {
            if let Some((tag, payload)) = read_frame_sync(&mut fs_stream).unwrap() {
                if tag == FRAME_RAW {
                    collected.extend_from_slice(&payload);
                    if String::from_utf8_lossy(&collected).contains("ping-mux") {
                        break;
                    }
                }
            }
        }
        assert!(
            String::from_utf8_lossy(&collected).contains("ping-mux"),
            "expected echoed bytes on attached stream, got {:?}",
            String::from_utf8_lossy(&collected)
        );

        // Paste RPC delivers text + enter directly to PTY.
        assert_eq!(
            daemon.rpc(&ClientReq::Paste {
                name: "aoe_test_io_33333333".to_string(),
                text: "pasted-msg".to_string(),
                delay_enter_ms: Some(0),
            }),
            DaemonResp::Ok
        );
        let saw_paste = poll_until(Duration::from_secs(3), || {
            match daemon.rpc(&ClientReq::Capture {
                name: "aoe_test_io_33333333".to_string(),
                lines: Some(50),
                format: CaptureFormat::Plain,
                include_scrollback: true,
            }) {
                DaemonResp::Captured { text, .. } => text.contains("pasted-msg"),
                _ => false,
            }
        });
        assert!(saw_paste, "expected pasted text in pane capture");

        // Detach cleanly.
        write_control_sync(&mut fs_stream, &ClientReq::Detach).unwrap();
        let deadline = std::time::Instant::now() + Duration::from_secs(3);
        let mut detached = false;
        while std::time::Instant::now() < deadline {
            if let Some((tag, payload)) = read_frame_sync(&mut fs_stream).unwrap() {
                if tag == FRAME_CONTROL {
                    if let Ok(DaemonResp::Ok) = decode_control::<DaemonResp>(&payload) {
                        detached = true;
                        break;
                    }
                }
            }
        }
        assert!(detached, "expected Detach Ok ack");

        daemon.shutdown().await;
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn daemon_send_keys_non_literal_delivers_named_and_literal_tokens() {
        let daemon = TestDaemon::start().await;

        assert_eq!(
            daemon.rpc(&ClientReq::Spawn(SpawnRequest {
                name: "aoe_test_keys_44444444".to_string(),
                working_dir: "/tmp".to_string(),
                command: Some("cat".to_string()),
                env: HashMap::new(),
                unset_env: Vec::new(),
                exclude_desktop_env: false,
                cols: 80,
                rows: 24,
                scrollback_lines: Some(200),
            })),
            DaemonResp::Ok
        );

        // Regression test: non-literal SendKeys must deliver single-char/literal
        // tokens like "y" and "1" alongside named tokens like "Enter" rather than
        // dropping unknown tokens.
        assert_eq!(
            daemon.rpc(&ClientReq::SendKeys {
                name: "aoe_test_keys_44444444".to_string(),
                tokens: vec!["y".to_string(), "1".to_string(), "Enter".to_string()],
                literal: false,
                enter_delay_ms: None,
            }),
            DaemonResp::Ok
        );

        let saw_keys = poll_until(Duration::from_secs(3), || {
            match daemon.rpc(&ClientReq::Capture {
                name: "aoe_test_keys_44444444".to_string(),
                lines: Some(20),
                format: CaptureFormat::Plain,
                include_scrollback: true,
            }) {
                DaemonResp::Captured { text, .. } => text.contains("y1"),
                _ => false,
            }
        });
        assert!(saw_keys, "expected 'y1' delivered by non-literal SendKeys");

        daemon.shutdown().await;
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn daemon_spawn_env_unset_exclude_desktop_and_protected_flag() {
        let daemon = TestDaemon::start().await;

        let mut env = HashMap::new();
        env.insert("KEEP_ME".to_string(), "yes".to_string());
        assert_eq!(
            daemon.rpc(&ClientReq::Spawn(SpawnRequest {
                name: "aoe_test_env_55555555".to_string(),
                working_dir: "/tmp".to_string(),
                command: Some(
                    "printf 'KEEP=%s UNSET=%s DISP=%s\\n' \"$KEEP_ME\" \"${DROP_ME:-<unset>}\" \"${DISPLAY:-<unset>}\"; sleep 30"
                        .to_string(),
                ),
                env,
                unset_env: vec!["DROP_ME".to_string()],
                exclude_desktop_env: true,
                cols: 120,
                rows: 24,
                scrollback_lines: Some(200),
            })),
            DaemonResp::Ok
        );

        let env_ok = poll_until(Duration::from_secs(3), || {
            match daemon.rpc(&ClientReq::Capture {
                name: "aoe_test_env_55555555".to_string(),
                lines: Some(20),
                format: CaptureFormat::Plain,
                include_scrollback: true,
            }) {
                DaemonResp::Captured { text, .. } => {
                    text.contains("KEEP=yes UNSET=<unset> DISP=<unset>")
                }
                _ => false,
            }
        });
        assert!(
            env_ok,
            "expected KEEP=yes, DROP_ME unset, and DISPLAY excluded"
        );

        // Verify `start_command_protected` is false for normal commands and true
        // for commands launched via the protected ephemeral env-file wrapper.
        assert_eq!(
            daemon.rpc(&ClientReq::Spawn(SpawnRequest {
                name: "aoe_test_prot_66666666".to_string(),
                working_dir: "/tmp".to_string(),
                command: Some(format!(
                    "# {}; sleep 30",
                    crate::tmux::utils::PANE_ENV_FILE_PREFIX
                )),
                env: HashMap::new(),
                unset_env: Vec::new(),
                exclude_desktop_env: false,
                cols: 80,
                rows: 24,
                scrollback_lines: Some(200),
            })),
            DaemonResp::Ok
        );

        match daemon.rpc(&ClientReq::Metadata {
            names: Some(vec![
                "aoe_test_env_55555555".to_string(),
                "aoe_test_prot_66666666".to_string(),
            ]),
        }) {
            DaemonResp::MetadataBatch(metas) => {
                let normal = metas
                    .iter()
                    .find(|m| m.name == "aoe_test_env_55555555")
                    .expect("normal meta");
                let protected = metas
                    .iter()
                    .find(|m| m.name == "aoe_test_prot_66666666")
                    .expect("protected meta");
                assert!(!normal.start_command_protected);
                assert!(protected.start_command_protected);
            }
            other => panic!("expected MetadataBatch, got {other:?}"),
        }

        daemon.shutdown().await;
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn daemon_preview_subscriber_gets_snapshot_on_resize_and_respawn() {
        let daemon = TestDaemon::start().await;

        assert_eq!(
            daemon.rpc(&ClientReq::Spawn(SpawnRequest {
                name: "aoe_test_prev_77777777".to_string(),
                working_dir: "/tmp".to_string(),
                command: Some("printf 'GEN1\\n'; exit 3".to_string()),
                env: HashMap::new(),
                unset_env: Vec::new(),
                exclude_desktop_env: false,
                cols: 80,
                rows: 24,
                scrollback_lines: Some(200),
            })),
            DaemonResp::Ok
        );

        let mut prev_stream = daemon.connect();
        prev_stream
            .set_read_timeout(Some(Duration::from_secs(3)))
            .unwrap();
        write_control_sync(
            &mut prev_stream,
            &ClientReq::Attach {
                name: "aoe_test_prev_77777777".to_string(),
                role: ClientRole::Preview,
                cols: 0,
                rows: 0,
                want_snapshot: true,
            },
        )
        .unwrap();

        // Initial snapshot must preserve pane geometry (80x24) and skip unused ansi_rows.
        match read_control_sync::<_, DaemonResp>(&mut prev_stream).unwrap() {
            DaemonResp::Snapshot {
                cols,
                rows,
                ansi_rows,
                ..
            } => {
                assert_eq!((cols, rows), (80, 24));
                assert!(ansi_rows.is_empty(), "snapshot should skip eager ansi_rows");
            }
            other => panic!("expected initial Snapshot, got {other:?}"),
        }

        // Wait until pane exits (either via Exited control frame or metadata).
        let is_dead = poll_until(Duration::from_secs(3), || {
            match daemon.rpc(&ClientReq::Metadata {
                names: Some(vec!["aoe_test_prev_77777777".to_string()]),
            }) {
                DaemonResp::MetadataBatch(m) => m.first().is_some_and(|x| x.dead),
                _ => false,
            }
        });
        assert!(is_dead, "pane should exit with code 3");

        // Trigger a resize and respawn; preview subscriber must receive a
        // lightweight `Resized` frame on resize (no premature torn Snapshot)
        // and a fresh live `Snapshot` after respawn.
        assert_eq!(
            daemon.rpc(&ClientReq::Resize {
                name: "aoe_test_prev_77777777".to_string(),
                cols: 110,
                rows: 32,
                role: ClientRole::Preview,
                owner: None,
            }),
            DaemonResp::Ok
        );
        assert_eq!(
            daemon.rpc(&ClientReq::Respawn {
                name: "aoe_test_prev_77777777".to_string(),
                working_dir: "/tmp".to_string(),
                command: Some("printf 'GEN2\\n'; sleep 30".to_string()),
                env: HashMap::new(),
            }),
            DaemonResp::Ok
        );

        let mut saw_resized = false;
        let mut saw_respawned_snap = false;
        let deadline = std::time::Instant::now() + Duration::from_secs(3);
        while std::time::Instant::now() < deadline && (!saw_resized || !saw_respawned_snap) {
            if let Some((tag, payload)) = read_frame_sync(&mut prev_stream).unwrap() {
                if tag == FRAME_CONTROL {
                    match decode_control::<DaemonResp>(&payload) {
                        Ok(DaemonResp::Resized { cols, rows }) if (cols, rows) == (110, 32) => {
                            saw_resized = true;
                        }
                        Ok(DaemonResp::Snapshot {
                            cols, rows, dead, ..
                        }) if (cols, rows) == (110, 32) && !dead => {
                            saw_respawned_snap = true;
                        }
                        _ => {}
                    }
                }
            }
        }
        assert!(
            saw_resized,
            "preview subscriber must receive lightweight Resized(110, 32) frame on resize"
        );
        assert!(
            saw_respawned_snap,
            "preview subscriber must receive live Snapshot after respawn"
        );

        daemon.shutdown().await;
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn daemon_capture_waits_for_dec_2026_synchronized_update_end() {
        let daemon = TestDaemon::start().await;
        let name = "aoe_test_sync2026_88888888";

        // Emit baseline text, then open DEC 2026 + clear screen, hold 35ms,
        // and paint FINAL_SYNC_FRAME + close DEC 2026.
        let script = concat!(
            "printf 'BEFORE_SYNC\\n'; ",
            "sleep 0.05; ",
            "printf '\\033[?2026h\\033[2J\\033[H'; ",
            "sleep 0.04; ",
            "printf 'FINAL_SYNC_FRAME\\033[?2026l\\n'; ",
            "sleep 30"
        );
        assert_eq!(
            daemon.rpc(&ClientReq::Spawn(SpawnRequest {
                name: name.to_string(),
                working_dir: "/tmp".to_string(),
                command: Some(script.to_string()),
                env: HashMap::new(),
                unset_env: Vec::new(),
                exclude_desktop_env: false,
                cols: 80,
                rows: 24,
                scrollback_lines: Some(200),
            })),
            DaemonResp::Ok
        );

        let pane = daemon.state.get_pane(name).expect("pane registered");
        // Wait until the pane enters the DEC 2026 synchronized update window.
        let entered_sync = poll_until(Duration::from_secs(3), || {
            pane.sync_update_active.load(Ordering::Acquire)
        });
        assert!(
            entered_sync,
            "pane should observe DEC 2026 begin marker from child"
        );

        // Capture while DEC 2026 is open: daemon must wait for CSI ? 2026 l
        // instead of returning the blank mid-clear grid.
        match daemon.rpc(&ClientReq::Capture {
            name: name.to_string(),
            lines: Some(24),
            format: CaptureFormat::Plain,
            include_scrollback: false,
        }) {
            DaemonResp::Captured { text, .. } => {
                assert!(
                    text.contains("FINAL_SYNC_FRAME"),
                    "capture during DEC 2026 should wait for completed frame, got: {text:?}"
                );
            }
            other => panic!("expected Captured, got {other:?}"),
        }

        daemon.shutdown().await;
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn daemon_persists_snapshots_on_exit_idle_kill_and_shutdown() {
        let snap_tmp = tempfile::Builder::new()
            .prefix("gsnap-")
            .tempdir_in("/tmp")
            .expect("snap tempdir");
        let snap_dir = snap_tmp.path().to_path_buf();
        let daemon = TestDaemon::start_with_snapshot_config(
            Some(snap_dir.clone()),
            80,
            Duration::from_millis(200),
            Duration::from_millis(50),
        )
        .await;

        let spawn_with_id = |name: &str, id: &str, cmd: &str| {
            let mut env = HashMap::new();
            env.insert(
                crate::tmux::env::AOE_INSTANCE_ID_KEY.to_string(),
                id.to_string(),
            );
            assert_eq!(
                daemon.rpc(&ClientReq::Spawn(SpawnRequest {
                    name: name.to_string(),
                    working_dir: "/tmp".to_string(),
                    command: Some(cmd.to_string()),
                    env,
                    unset_env: Vec::new(),
                    exclude_desktop_env: false,
                    cols: 80,
                    rows: 24,
                    scrollback_lines: Some(200),
                })),
                DaemonResp::Ok
            );
        };

        // 1. Exit trigger
        spawn_with_id(
            "aoe_exit_11111111",
            "sess_exit_1111",
            "printf 'EXIT_SNAP_BODY\\n'; exit 0",
        );
        let exit_saved = poll_until(Duration::from_secs(3), || {
            crate::session::snapshots::load_session_snapshot_in_dir(&snap_dir, "sess_exit_1111")
                .is_some_and(|s| s.contains("EXIT_SNAP_BODY"))
        });
        assert!(exit_saved, "pane exit must persist last-screen snapshot");

        // 2. Idle trigger
        spawn_with_id(
            "aoe_idle_22222222",
            "sess_idle_2222",
            "printf 'IDLE_SNAP_BODY\\n'; sleep 30",
        );
        let idle_saved = poll_until(Duration::from_secs(3), || {
            crate::session::snapshots::load_session_snapshot_in_dir(&snap_dir, "sess_idle_2222")
                .is_some_and(|s| s.contains("IDLE_SNAP_BODY"))
        });
        assert!(idle_saved, "idle sweep must persist last-screen snapshot");

        // 3. Auxiliary terminal pane must NOT overwrite agent snapshot
        spawn_with_id(
            "aoe_term_idle_22222222",
            "sess_idle_2222",
            "printf 'TERM_SHOULD_NOT_OVERWRITE\\n'; exit 0",
        );
        let term_dead = poll_until(Duration::from_secs(3), || {
            match daemon.rpc(&ClientReq::Metadata {
                names: Some(vec!["aoe_term_idle_22222222".to_string()]),
            }) {
                DaemonResp::MetadataBatch(m) => m.first().is_some_and(|x| x.dead),
                _ => false,
            }
        });
        assert!(term_dead);
        let after_term =
            crate::session::snapshots::load_session_snapshot_in_dir(&snap_dir, "sess_idle_2222")
                .unwrap_or_default();
        assert!(
            after_term.contains("IDLE_SNAP_BODY")
                && !after_term.contains("TERM_SHOULD_NOT_OVERWRITE"),
            "terminal pane must not overwrite agent snapshot: {after_term:?}"
        );

        // 4. Kill trigger
        spawn_with_id(
            "aoe_kill_33333333",
            "sess_kill_3333",
            "printf 'KILL_SNAP_BODY\\n'; sleep 30",
        );
        let kill_ready = poll_until(Duration::from_secs(3), || {
            match daemon.rpc(&ClientReq::Capture {
                name: "aoe_kill_33333333".to_string(),
                lines: Some(24),
                format: CaptureFormat::Plain,
                include_scrollback: false,
            }) {
                DaemonResp::Captured { text, .. } => text.contains("KILL_SNAP_BODY"),
                _ => false,
            }
        });
        assert!(kill_ready);
        assert_eq!(
            daemon.rpc(&ClientReq::Kill {
                name: "aoe_kill_33333333".to_string(),
            }),
            DaemonResp::Ok
        );
        let kill_snap =
            crate::session::snapshots::load_session_snapshot_in_dir(&snap_dir, "sess_kill_3333")
                .unwrap_or_default();
        assert!(
            kill_snap.contains("KILL_SNAP_BODY"),
            "handle_kill must persist last-screen snapshot: {kill_snap:?}"
        );

        // 5. Daemon shutdown trigger
        spawn_with_id(
            "aoe_shut_44444444",
            "sess_shut_4444",
            "printf 'SHUTDOWN_SNAP_BODY\\n'; sleep 30",
        );
        let shut_ready = poll_until(Duration::from_secs(3), || {
            match daemon.rpc(&ClientReq::Capture {
                name: "aoe_shut_44444444".to_string(),
                lines: Some(24),
                format: CaptureFormat::Plain,
                include_scrollback: false,
            }) {
                DaemonResp::Captured { text, .. } => text.contains("SHUTDOWN_SNAP_BODY"),
                _ => false,
            }
        });
        assert!(shut_ready);
        daemon.shutdown().await;

        let shut_snap =
            crate::session::snapshots::load_session_snapshot_in_dir(&snap_dir, "sess_shut_4444")
                .unwrap_or_default();
        assert!(
            shut_snap.contains("SHUTDOWN_SNAP_BODY"),
            "daemon shutdown must persist last-screen snapshot: {shut_snap:?}"
        );
    }

    #[test]
    fn concurrent_attach_and_streaming_has_zero_duplicate_or_dropped_bytes() {
        // Exercise the exact `vt -> subscribers` lock order shared between
        // `pty_reader_loop` and `ManagedPane::attach_subscriber`: streaming
        // chunks while attaching must never duplicate a marker into both the
        // initial `Snapshot` and `FRAME_RAW`, nor drop any marker between them.
        let pane = Arc::new(ManagedPane::new_shell_state(
            "attach-stream-race".to_string(),
            80,
            24,
            500,
            VtEngineMode::Vt100,
            None,
        ));

        const TOTAL: usize = 200;
        let producer_pane = Arc::clone(&pane);
        let producer = std::thread::spawn(move || {
            for i in 0..TOTAL {
                let line = format!("LINE_{i:04}\r\n");
                {
                    let mut vt = producer_pane.vt.lock().unwrap_or_else(|p| p.into_inner());
                    let _ = vt.process(line.as_bytes());
                    producer_pane.broadcast_raw(line.as_bytes());
                }
                if i % 17 == 0 {
                    std::thread::yield_now();
                }
            }
        });

        // Wait briefly so some lines are already in the VT before attach.
        std::thread::sleep(Duration::from_millis(1));
        let (mut sub_rx, _lagged, snap, _exit_gen) = pane
            .attach_subscriber(1, ClientRole::Fullscreen, true, 0, 0)
            .expect("attach_subscriber");
        producer.join().expect("producer thread");

        let DaemonResp::Snapshot { vt_bytes, .. } = snap.expect("initial snapshot") else {
            panic!("expected Snapshot response");
        };

        let mut client_vt = create_vt_backend(80, 24, 500, VtEngineMode::Vt100);
        let _ = client_vt.process(&vt_bytes);
        while let Ok(msg) = sub_rx.try_recv() {
            if let SubscriberMsg::Raw(bytes) = msg {
                let _ = client_vt.process(&bytes);
            }
        }

        let plain = client_vt.render_plain(None);
        for i in 0..TOTAL {
            let marker = format!("LINE_{i:04}");
            let count = plain.matches(&marker).count();
            assert_eq!(
                count, 1,
                "marker {marker} expected exactly once (no dup/drop), saw {count} in:\n{plain}"
            );
        }
    }

    #[tokio::test]
    async fn handle_attached_session_delivers_exited_when_want_snapshot_false_on_dead_pane() {
        let (shutdown_tx, _shutdown_rx) = oneshot::channel();
        let state = Arc::new(DaemonState::new(VtEngineMode::Vt100, shutdown_tx));
        let pane = Arc::new(ManagedPane::new_shell_state(
            "dead-nosnap".to_string(),
            80,
            24,
            100,
            VtEngineMode::Vt100,
            None,
        ));
        pane.generation.store(1, Ordering::Release);
        *pane.exit_code.lock().unwrap() = Some(7);
        pane.dead.store(true, Ordering::Release);
        state
            .panes
            .write()
            .unwrap()
            .insert("dead-nosnap".to_string(), pane);

        let (server_io, client_io) = tokio::io::duplex(16 * 1024);
        let (mut srv_r, mut srv_w) = tokio::io::split(server_io);
        let (mut cli_r, cli_w) = tokio::io::split(client_io);
        let mut srv_reader = AsyncFrameReader::new();
        let state_bg = Arc::clone(&state);

        let task = tokio::spawn(async move {
            handle_attached_session(
                &mut srv_reader,
                &mut srv_r,
                &mut srv_w,
                &state_bg,
                "dead-nosnap",
                ClientRole::Preview,
                0,
                0,
                false,
            )
            .await
        });

        let mut cli_reader = AsyncFrameReader::new();
        let (tag1, p1) =
            tokio::time::timeout(Duration::from_secs(2), cli_reader.next_frame(&mut cli_r))
                .await
                .expect("timeout reading Ok")
                .expect("read Ok")
                .expect("frame 1");
        assert_eq!(tag1, FRAME_CONTROL);
        assert_eq!(decode_control::<DaemonResp>(&p1).unwrap(), DaemonResp::Ok);

        let (tag2, p2) =
            tokio::time::timeout(Duration::from_secs(2), cli_reader.next_frame(&mut cli_r))
                .await
                .expect("timeout reading Exited")
                .expect("read Exited")
                .expect("frame 2");
        assert_eq!(tag2, FRAME_CONTROL);
        assert_eq!(
            decode_control::<DaemonResp>(&p2).unwrap(),
            DaemonResp::Exited {
                name: "dead-nosnap".to_string(),
                exit_code: Some(7),
            }
        );

        drop(cli_w);
        drop(cli_r);
        let _ = task.await;
    }

    #[tokio::test]
    async fn handle_attached_session_delivers_exited_even_when_subscriber_queue_is_full() {
        let (shutdown_tx, _shutdown_rx) = oneshot::channel();
        let state = Arc::new(DaemonState::new(VtEngineMode::Vt100, shutdown_tx));
        let pane = Arc::new(ManagedPane::new_shell_state(
            "full-queue-exit".to_string(),
            80,
            24,
            100,
            VtEngineMode::Vt100,
            None,
        ));
        pane.generation.store(1, Ordering::Release);
        state
            .panes
            .write()
            .unwrap()
            .insert("full-queue-exit".to_string(), Arc::clone(&pane));

        let (server_io, client_io) = tokio::io::duplex(64 * 1024);
        let (mut srv_r, mut srv_w) = tokio::io::split(server_io);
        let (mut cli_r, cli_w) = tokio::io::split(client_io);
        let mut srv_reader = AsyncFrameReader::new();
        let state_bg = Arc::clone(&state);

        let task = tokio::spawn(async move {
            handle_attached_session(
                &mut srv_reader,
                &mut srv_r,
                &mut srv_w,
                &state_bg,
                "full-queue-exit",
                ClientRole::Web,
                0,
                0,
                true,
            )
            .await
        });

        let mut cli_reader = AsyncFrameReader::new();
        let (tag1, p1) =
            tokio::time::timeout(Duration::from_secs(2), cli_reader.next_frame(&mut cli_r))
                .await
                .expect("timeout reading Snapshot")
                .expect("read Snapshot")
                .expect("snapshot frame");
        assert_eq!(tag1, FRAME_CONTROL);
        assert!(matches!(
            decode_control::<DaemonResp>(&p1).unwrap(),
            DaemonResp::Snapshot { dead: false, .. }
        ));

        // Saturate the Web subscriber's bounded queue (cap = SUBSCRIBER_QUEUE_PREVIEW)
        // directly so `broadcast_control(Exited)` hits TrySendError::Full and drops
        // the queued Exited frame — `exited_notify` must still guarantee delivery.
        {
            let subs = pane.subscribers.lock().unwrap();
            assert_eq!(subs.len(), 1);
            let tx = &subs[0].tx;
            while tx
                .try_send(SubscriberMsg::Raw(Arc::from(b"x".as_slice())))
                .is_ok()
            {}
        }
        *pane.exit_code.lock().unwrap() = Some(13);
        pane.dead.store(true, Ordering::Release);
        pane.broadcast_control(DaemonResp::Exited {
            name: "full-queue-exit".to_string(),
            exit_code: Some(13),
        });
        pane.exited_notify.notify_waiters();

        // Drain frames from the client side and confirm Exited arrives.
        let mut saw_exited = None;
        let deadline = tokio::time::Instant::now() + Duration::from_secs(3);
        while tokio::time::Instant::now() < deadline {
            match tokio::time::timeout(
                Duration::from_millis(500),
                cli_reader.next_frame(&mut cli_r),
            )
            .await
            {
                Ok(Ok(Some((FRAME_CONTROL, payload)))) => {
                    if let Ok(DaemonResp::Exited { exit_code, .. }) = decode_control(&payload) {
                        saw_exited = Some(exit_code);
                        break;
                    }
                }
                Ok(Ok(Some((FRAME_RAW, _)))) => continue,
                _ => break,
            }
        }
        assert_eq!(
            saw_exited,
            Some(Some(13)),
            "Exited must be delivered even when subscriber queue was full"
        );

        drop(cli_w);
        drop(cli_r);
        let _ = task.await;
    }

    #[test]
    fn concurrent_resize_arbitration_keeps_vt_and_atomic_dims_in_sync() {
        let pane = Arc::new(ManagedPane::new_shell_state(
            "resize-race".to_string(),
            80,
            24,
            100,
            VtEngineMode::Vt100,
            None,
        ));
        let sizes = [(90u16, 30u16), (120, 40), (60, 18), (100, 35)];
        let handles: Vec<_> = (0..4)
            .map(|t| {
                let p = Arc::clone(&pane);
                std::thread::spawn(move || {
                    for i in 0..50 {
                        let (c, r) = sizes[(t + i) % sizes.len()];
                        let _ = p.resize_arbitrated(c, r, ClientRole::Fullscreen, None);
                    }
                })
            })
            .collect();
        for h in handles {
            h.join().expect("resize thread");
        }
        let vt_size = pane.vt.lock().unwrap().size();
        let atomic_size = (
            pane.cols.load(Ordering::Acquire),
            pane.rows.load(Ordering::Acquire),
        );
        assert_eq!(
            vt_size, atomic_size,
            "VT size and atomic cols/rows must stay identical after concurrent resizes"
        );
    }

    #[tokio::test]
    async fn respawn_after_kill_rejects_without_spawning_orphan() {
        let (shutdown_tx, _shutdown_rx) = oneshot::channel();
        let state = Arc::new(DaemonState::new(VtEngineMode::Vt100, shutdown_tx));
        let pane = Arc::new(ManagedPane::new_shell_state(
            "kill-respawn-race".to_string(),
            80,
            24,
            100,
            VtEngineMode::Vt100,
            None,
        ));
        pane.killed.store(true, Ordering::Release);
        state
            .panes
            .write()
            .unwrap()
            .insert("kill-respawn-race".to_string(), Arc::clone(&pane));

        let resp = handle_respawn(
            &state,
            "kill-respawn-race",
            "/tmp",
            Some("sleep 30"),
            &HashMap::new(),
        )
        .await;
        assert!(
            matches!(resp, DaemonResp::Err { .. }),
            "respawn on a killed pane must fail instead of spawning an orphan: {resp:?}"
        );
        assert_eq!(
            pane.child_pid.load(Ordering::Acquire),
            0,
            "killed pane must never spawn a child process"
        );
    }

    #[test]
    fn managed_pane_tracks_osc_7501_133_arbitration_osc7_osc9_4_and_reset() {
        use super::super::vt_backend::{ProgramBlockedKind, ProgressState};

        let pane = ManagedPane::new_shell_state(
            "proto-pane".to_string(),
            80,
            24,
            200,
            VtEngineMode::Vt100,
            None,
        );

        // Feed OSC 7 + OSC 7501 blocked + OSC 9;4 progress + wedged modes.
        let chunk = b"\x1b]7;file://host/Users/dev/app%20one\x07\
                      \x1b]7501;state=blocked:kind=question:app=codex:msg=U2hpcCBpdD8=\x1b\\\
                      \x1b]9;4;1;60\x07\x1b[?1003h\x1b[?2004h";
        let (effects, alt) = {
            let mut vt = pane.vt.lock().unwrap();
            let eff = vt.process(chunk);
            (eff, vt.modes().alternate_screen)
        };
        pane.apply_protocol_effects(&effects, alt, Some("codex"));

        let meta = pane.metadata();
        assert_eq!(meta.cwd.as_deref(), Some("/Users/dev/app one"));
        assert_eq!(
            meta.program_status
                .as_ref()
                .map(|s| (s.state, s.blocked_kind, s.msg.as_deref())),
            Some((
                ProgramStatusState::Blocked,
                Some(ProgramBlockedKind::Question),
                Some("Ship it?")
            ))
        );
        assert_eq!(
            meta.progress,
            Some(TerminalProgress {
                state: ProgressState::Normal,
                percent: Some(60),
            })
        );

        // Nested TUI/agent emitting OSC 133;D while foreground is "codex" MUST NOT retire status.
        let fake_finish = {
            let mut vt = pane.vt.lock().unwrap();
            vt.process(b"\x1b]133;D;0\x07")
        };
        pane.apply_protocol_effects(&fake_finish, false, Some("codex"));
        let meta_after_nested = pane.metadata();
        assert!(
            meta_after_nested.program_status.is_some(),
            "non-shell foreground must not retire active OSC 7501 status"
        );
        assert_eq!(meta_after_nested.last_command_exit_code, None);

        // Once interactive shell ("zsh") regains foreground and emits 133;D;0, retire stale status.
        pane.apply_protocol_effects(&fake_finish, false, Some("zsh"));
        let meta_after_shell = pane.metadata();
        assert_eq!(meta_after_shell.program_status, None);
        assert_eq!(meta_after_shell.shell_phase, ShellPromptPhase::Finished);
        assert_eq!(meta_after_shell.last_command_exit_code, Some(0));

        // OSC 9;4;0 clears progress.
        let clear_prog = {
            let mut vt = pane.vt.lock().unwrap();
            vt.process(b"\x1b]9;4;0\x07")
        };
        pane.apply_protocol_effects(&clear_prog, false, Some("zsh"));
        assert_eq!(pane.metadata().progress, None);

        // reset_terminal clears wedged mouse/bracketed-paste modes.
        assert!(pane.metadata().modes.mouse_any);
        pane.reset_terminal();
        assert!(!pane.metadata().modes.mouse_any);
        assert!(!pane.metadata().modes.bracketed_paste);
    }

    #[tokio::test]
    async fn prepare_handover_and_restore_preserve_pane_metadata_vt_and_buffered_output() {
        let tmp = tempfile::tempdir().expect("tempdir");
        let handover_file = tmp.path().join("mux.sock.handover.json");

        let (shutdown_tx, _shutdown_rx) = oneshot::channel();
        let state = Arc::new(DaemonState::new(VtEngineMode::Vt100, shutdown_tx));

        let pane = Arc::new(ManagedPane::new_shell_state(
            "handover-pane".to_string(),
            100,
            30,
            500,
            VtEngineMode::Vt100,
            None,
        ));
        {
            let mut vt = pane.vt.lock().unwrap();
            let eff = vt.process(
                b"\x1b]0;build-pane\x07\x1b]7;file://local/workspace/gato\x07hello before handover\r\n",
            );
            drop(vt);
            pane.apply_protocol_effects(&eff, false, Some("zsh"));
        }
        pane.hidden_env
            .lock()
            .unwrap()
            .insert("AOE_INSTANCE_ID".into(), "sess-42".into());
        pane.options
            .lock()
            .unwrap()
            .insert("@aoe_title".into(), "Gato Build".into());
        pane.append_handover_bytes(b"buffered tail line");

        state
            .panes
            .write()
            .unwrap()
            .insert("handover-pane".to_string(), Arc::clone(&pane));

        let resp = dispatch_rpc(
            &state,
            ClientReq::PrepareHandover {
                output_path: Some(handover_file.to_string_lossy().into_owned()),
            },
        )
        .await;
        let handover = match resp {
            DaemonResp::HandoverPrepared(h) => h,
            other => panic!("expected HandoverPrepared, got {other:?}"),
        };
        assert_eq!(handover.schema_version, HANDOVER_SCHEMA_VERSION);
        assert_eq!(handover.panes.len(), 1);
        assert_eq!(handover.panes[0].meta.name, "handover-pane");
        assert_eq!(
            handover.panes[0].meta.cwd.as_deref(),
            Some("/workspace/gato")
        );
        assert_eq!(handover.panes[0].buffered_output, b"buffered tail line");
        assert!(handover_file.exists());

        // Reload into a brand-new DaemonState from disk and verify full preservation.
        let loaded = HandoverState::read_from_path(&handover_file).expect("read handover file");
        let (tx2, _rx2) = oneshot::channel();
        let reloaded = DaemonState::new(VtEngineMode::Vt100, tx2);
        assert_eq!(reloaded.restore_handover(loaded), 1);

        let restored = reloaded.get_pane("handover-pane").expect("restored pane");
        let meta = restored.metadata();
        assert_eq!(meta.cols, 100);
        assert_eq!(meta.rows, 30);
        assert_eq!(meta.title, "build-pane");
        assert_eq!(meta.cwd.as_deref(), Some("/workspace/gato"));
        assert_eq!(
            restored
                .options
                .lock()
                .unwrap()
                .get("@aoe_title")
                .map(String::as_str),
            Some("Gato Build")
        );
        let plain = restored.vt.lock().unwrap().render_plain(None);
        assert!(plain.contains("hello before handover"), "plain={plain:?}");
        assert!(plain.contains("buffered tail line"), "plain={plain:?}");
    }

    #[test]
    fn resize_arbitrated_locked_protects_fullscreen_and_size_owner_from_narrow_resizes() {
        let pane = ManagedPane::new_shell_state(
            "observer-resize-guard".to_string(),
            160,
            48,
            200,
            VtEngineMode::Vt100,
            None,
        );

        // 1. Active Fullscreen subscriber protects desktop geometry from narrow Web/Preview resizes.
        let (_sub_rx, _lagged, _snap, _exit_gen) = pane
            .attach_subscriber(1, ClientRole::Fullscreen, false, 0, 0)
            .expect("attach fullscreen subscriber");

        {
            let _guard = pane.resize_lock.lock().unwrap();
            assert!(
                !pane
                    .resize_arbitrated_locked(48, 30, ClientRole::Web, None)
                    .unwrap(),
                "narrow Web resize must not shrink active Fullscreen pane"
            );
            assert!(
                !pane
                    .resize_arbitrated_locked(48, 30, ClientRole::Web, Some("mobile-1"))
                    .unwrap(),
                "narrow Web resize with owner id must not shrink active Fullscreen pane"
            );
            assert!(
                !pane
                    .resize_arbitrated_locked(40, 20, ClientRole::Preview, None)
                    .unwrap(),
                "narrow Preview resize must not shrink active Fullscreen pane"
            );
        }
        assert_eq!(
            (
                pane.cols.load(Ordering::Acquire),
                pane.rows.load(Ordering::Acquire)
            ),
            (160, 48)
        );
        assert_eq!(pane.vt.lock().unwrap().size(), (160, 48));

        // 2. Even without Fullscreen attached, an active `@aoe_size_owner` lease protects the
        //    holder's geometry from narrow Web/Preview resizes from other clients.
        pane.remove_subscriber(1);
        {
            let mut opts = pane.options.lock().unwrap();
            opts.insert(SIZE_OWNER_OPT.to_string(), "desktop-web-1".to_string());
            opts.insert(SIZE_OWNER_HB_OPT.to_string(), now_ms().to_string());
        }

        {
            let _guard = pane.resize_lock.lock().unwrap();
            assert!(
                !pane
                    .resize_arbitrated_locked(48, 30, ClientRole::Web, None)
                    .unwrap(),
                "unowned narrow Web resize must not stomp active @aoe_size_owner"
            );
            assert!(
                !pane
                    .resize_arbitrated_locked(48, 30, ClientRole::Web, Some("mobile-web-2"))
                    .unwrap(),
                "non-owner narrow Web resize must not stomp active @aoe_size_owner"
            );
            assert!(
                !pane
                    .resize_arbitrated_locked(44, 28, ClientRole::Preview, None)
                    .unwrap(),
                "narrow Preview resize must not stomp active @aoe_size_owner"
            );
        }
        assert_eq!(
            (
                pane.cols.load(Ordering::Acquire),
                pane.rows.load(Ordering::Acquire)
            ),
            (160, 48)
        );
        assert_eq!(pane.vt.lock().unwrap().size(), (160, 48));

        // 3. The active `@aoe_size_owner` itself (and Fullscreen) remain permitted to resize.
        {
            let _guard = pane.resize_lock.lock().unwrap();
            assert!(
                pane.resize_arbitrated_locked(140, 42, ClientRole::Web, Some("desktop-web-1"))
                    .unwrap(),
                "matching @aoe_size_owner should be allowed to resize"
            );
        }
        assert_eq!(
            (
                pane.cols.load(Ordering::Acquire),
                pane.rows.load(Ordering::Acquire)
            ),
            (140, 42)
        );
        assert_eq!(pane.vt.lock().unwrap().size(), (140, 42));

        {
            let _guard = pane.resize_lock.lock().unwrap();
            assert!(
                pane.resize_arbitrated_locked(180, 52, ClientRole::Fullscreen, None)
                    .unwrap(),
                "Fullscreen should override @aoe_size_owner"
            );
        }
        assert_eq!(
            (
                pane.cols.load(Ordering::Acquire),
                pane.rows.load(Ordering::Acquire)
            ),
            (180, 52)
        );
        assert_eq!(pane.vt.lock().unwrap().size(), (180, 52));
    }
}
