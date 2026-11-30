//! Shared in-process VT channel.
//!
//! A `tmux pipe-pane -IO` stream feeds a pane's raw output into an in-process
//! [`vt100::Parser`] (a real grid: alt-screen buffer, cursor, mouse/DEC modes),
//! and the same full-duplex unix socket carries keystroke bytes back to the
//! pane. tmux still owns the pane (process, persistence, kill-tree); only the
//! live render/input transport lives here.
//!
//! One [`VtChannel`] per tmux session, shared and refcounted by native live
//! previews. The channel tears down (disables the pipe, stops the forwarder)
//! when the last `Arc` drops. Unix-only; the whole module is `#[cfg(unix)]`.

use std::collections::HashMap;
use std::io::Read;
use std::os::fd::AsRawFd;
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicU16, AtomicU64, Ordering};
use std::sync::{Arc, Condvar, LazyLock, Mutex, Weak};
use std::time::{Duration, Instant};

use base64::Engine;

use crate::tmux::PaneCursor;

/// Largest base64 payload an OSC 52 sequence may carry before the scanner
/// abandons it (the TUI-side `copy_to_clipboard` truncates at 1 MiB of raw
/// bytes anyway, and an unbounded accumulator would let a malformed stream
/// grow it forever).
const OSC52_MAX_PAYLOAD: usize = 2 * 1024 * 1024;

#[derive(Clone, Copy, PartialEq)]
enum Osc52State {
    /// Searching for the next ESC.
    Idle,
    /// Seen `ESC`.
    Esc,
    /// Seen `ESC ]`.
    OscStart,
    /// Seen `ESC ] 5`.
    Five,
    /// Seen `ESC ] 5 2`.
    Two,
    /// Inside the selection-target params (`c`, `p`, ...), up to the `;`
    /// that opens the payload.
    Params,
    /// Accumulating the base64 payload.
    Payload,
    /// Seen `ESC` inside the payload: either the opening of an ST
    /// terminator (`ESC \`) or, in a tmux-passthrough-wrapped sequence,
    /// the first half of a doubled `ESC ESC \`.
    PayloadEsc,
}

/// Incremental OSC 52 clipboard-write extractor for the raw pane stream.
///
/// The wrapped agent's "copy" comes out of the pane as
/// `ESC ] 52 ; <targets> ; <base64> BEL|ST` (possibly tmux-passthrough
/// wrapped, which doubles the inner ESCs). The stream arrives in arbitrary
/// read-sized chunks, so the scanner is a per-byte state machine that
/// carries its state across `feed` calls; a sequence split at any byte
/// boundary still extracts.
///
/// Query (`?`) and empty payloads are skipped: a query is a read request,
/// and forwarding an empty write would *clear* the host clipboard, which is
/// never what a dropped or malformed copy should do.
struct Osc52Scanner {
    state: Osc52State,
    params_len: usize,
    payload: Vec<u8>,
}

impl Osc52Scanner {
    fn new() -> Self {
        Self {
            state: Osc52State::Idle,
            params_len: 0,
            payload: Vec::new(),
        }
    }

    /// Scan one chunk; returns the decoded text of the last complete
    /// non-empty clipboard write it contains, if any.
    fn feed(&mut self, chunk: &[u8]) -> Option<String> {
        use Osc52State::*;
        if self.state == Idle && !chunk.contains(&0x1b) {
            return None;
        }
        let mut found = None;
        for &b in chunk {
            self.state = match (self.state, b) {
                (Idle, 0x1b) => Esc,
                (Idle, _) => Idle,
                (Esc, b']') => OscStart,
                (OscStart, b'5') => Five,
                (Five, b'2') => Two,
                (Two, b';') => {
                    self.params_len = 0;
                    Params
                }
                (Params, b';') => {
                    self.payload.clear();
                    Payload
                }
                (Params, 0x07) => Idle,
                (Params, 0x1b) => Esc,
                (Params, _) => {
                    // The targets field is a handful of selection letters;
                    // anything longer is not an OSC 52 we understand.
                    self.params_len += 1;
                    if self.params_len > 16 {
                        Idle
                    } else {
                        Params
                    }
                }
                (Payload, 0x07) => {
                    if let Some(text) = self.complete() {
                        found = Some(text);
                    }
                    Idle
                }
                (Payload, 0x1b) => PayloadEsc,
                (Payload, c) if is_payload_byte(c) => {
                    if self.payload.len() >= OSC52_MAX_PAYLOAD {
                        self.abort();
                        Idle
                    } else {
                        self.payload.push(c);
                        Payload
                    }
                }
                (Payload, _) => {
                    self.abort();
                    Idle
                }
                (PayloadEsc, b'\\') => {
                    if let Some(text) = self.complete() {
                        found = Some(text);
                    }
                    Idle
                }
                // A tmux-passthrough-wrapped sequence doubles inner ESCs,
                // so its ST arrives as `ESC ESC \`.
                (PayloadEsc, 0x1b) => PayloadEsc,
                (PayloadEsc, _) => {
                    self.abort();
                    Idle
                }
                // Any non-matching byte after a bare ESC: restart if it is
                // itself an ESC (`ESC ESC ]` from tmux passthrough doubling),
                // else fall back to searching.
                (Esc | OscStart | Five | Two, 0x1b) => Esc,
                (Esc | OscStart | Five | Two, _) => Idle,
            };
        }
        found
    }

    /// Free accumulated payload storage on overflow or malformed abort so a
    /// rejected OSC 52 sequence cannot retain up to `OSC52_MAX_PAYLOAD` bytes.
    fn abort(&mut self) {
        self.payload = Vec::new();
    }

    /// Decode the accumulated payload; `None` for queries, empty writes,
    /// and undecodable base64.
    fn complete(&mut self) -> Option<String> {
        let payload = std::mem::take(&mut self.payload);
        if payload.is_empty() || payload.contains(&b'?') {
            return None;
        }
        let decoded = base64::engine::general_purpose::STANDARD
            .decode(&payload)
            .or_else(|_| base64::engine::general_purpose::STANDARD_NO_PAD.decode(&payload))
            .ok()?;
        if decoded.is_empty() {
            return None;
        }
        Some(String::from_utf8_lossy(&decoded).into_owned())
    }
}

/// Bytes legal inside the OSC 52 payload: base64 plus `?` (a clipboard
/// query, recognised so the sequence parses to completion and is then
/// skipped rather than aborting mid-sequence).
fn is_payload_byte(b: u8) -> bool {
    b.is_ascii_alphanumeric() || matches!(b, b'+' | b'/' | b'=' | b'?')
}

/// `aoe __vt-pipe <socket>`: the bidirectional `pipe-pane -IO` forwarder. tmux
/// connects the pane's OUTPUT to this process's stdin and the pane's INPUT to
/// its stdout, so:
///   - stdin (pane output) -> socket  (a viewer reads it into a vt100 grid)
///   - socket -> stdout (pane input)  (a viewer writes keystrokes, no fork)
///
/// One full-duplex unix socket carries both directions. Unbuffered: direct
/// `write(2)` per chunk so a keystroke is not stalled behind a stdio buffer.
pub(crate) fn run_pipe(socket: &str) -> std::io::Result<()> {
    use std::io::Write;
    let sock_r = UnixStream::connect(socket)?;
    let mut sock_w = sock_r.try_clone()?;

    // stdin (pane output) -> socket
    let pump_out = std::thread::spawn(move || {
        let mut stdin = std::io::stdin().lock();
        let mut buf = [0u8; 8192];
        loop {
            match stdin.read(&mut buf) {
                Ok(0) => break,
                Ok(n) => {
                    if sock_w.write_all(&buf[..n]).is_err() {
                        break;
                    }
                }
                Err(_) => break,
            }
        }
        let _ = sock_w.shutdown(std::net::Shutdown::Write);
    });

    // socket -> stdout (pane input)
    let mut sock_r = sock_r;
    let mut stdout = std::io::stdout().lock();
    let mut buf = [0u8; 4096];
    loop {
        match sock_r.read(&mut buf) {
            Ok(0) => break,
            Ok(n) => {
                if stdout.write_all(&buf[..n]).is_err() {
                    break;
                }
                let _ = stdout.flush();
            }
            Err(_) => break,
        }
    }
    let _ = pump_out.join();
    Ok(())
}

/// Live channels keyed by tmux session name, held weakly so the entry vanishes
/// once the last viewer drops its `Arc`. `acquire` upgrades or re-arms.
static REGISTRY: LazyLock<Mutex<HashMap<String, Weak<VtChannel>>>> =
    LazyLock::new(|| Mutex::new(HashMap::new()));

/// Per-session arm locks: concurrent `acquire`s for one session must not both
/// run `arm`, because the second `tmux pipe-pane` replaces the first's pipe,
/// and whichever channel then loses the registry race `Drop`s, disabling the
/// SURVIVOR's pipe and leaving the pane with no pipe at all. Serializing the
/// arm makes the loser wait and adopt the winner's live channel instead. Kept
/// separate from `REGISTRY`'s lock, which is taken on every keystroke and
/// must never wait out an arm (~500ms). Entries are pruned once no acquire
/// holds them, so the map tracks in-flight arms, not session history.
static ARM_LOCKS: LazyLock<Mutex<HashMap<String, Arc<Mutex<()>>>>> =
    LazyLock::new(|| Mutex::new(HashMap::new()));

/// Read-only OSC 52 observers need the same in-process sharing as VT grids:
/// `pipe-pane` permits one command per pane, so two browser connections must
/// hold one observer rather than replacing each other's forwarder.
static OSC52_REGISTRY: LazyLock<Mutex<HashMap<String, Weak<Osc52Channel>>>> =
    LazyLock::new(|| Mutex::new(HashMap::new()));
static OSC52_ARM_LOCKS: LazyLock<Mutex<HashMap<String, Arc<Mutex<()>>>>> =
    LazyLock::new(|| Mutex::new(HashMap::new()));

/// Minimum interval between repeated "pipe owned by another process" log lines
/// for the same pane target. The first contention logs at `info`; subsequent
/// 3-second re-arm probes stay silent until ownership is acquired and later
/// contended again, or this reminder window elapses (logged at `debug`).
const VT_CONTENTION_LOG_COOLDOWN: Duration = Duration::from_secs(300);
const VT_CONTENTION_LOG_MAX_ENTRIES: usize = 256;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ContentionLogDecision {
    FirstInfo,
    PeriodicDebug,
    Suppress,
}

#[derive(Default)]
struct ContentionLogGate {
    entries: HashMap<String, Instant>,
}

impl ContentionLogGate {
    fn record(&mut self, target: &str, now: Instant) -> ContentionLogDecision {
        if let Some(last) = self.entries.get_mut(target) {
            if now.saturating_duration_since(*last) >= VT_CONTENTION_LOG_COOLDOWN {
                *last = now;
                ContentionLogDecision::PeriodicDebug
            } else {
                ContentionLogDecision::Suppress
            }
        } else {
            if self.entries.len() >= VT_CONTENTION_LOG_MAX_ENTRIES {
                self.entries.retain(|_, ts| {
                    now.saturating_duration_since(*ts) < VT_CONTENTION_LOG_COOLDOWN
                });
                if self.entries.len() >= VT_CONTENTION_LOG_MAX_ENTRIES {
                    if let Some(oldest_key) = self
                        .entries
                        .iter()
                        .min_by_key(|(_, ts)| **ts)
                        .map(|(k, _)| k.clone())
                    {
                        self.entries.remove(&oldest_key);
                    }
                }
            }
            self.entries.insert(target.to_string(), now);
            ContentionLogDecision::FirstInfo
        }
    }

    fn clear(&mut self, target: &str) {
        self.entries.remove(target);
    }
}

static VT_CONTENTION_LOG: LazyLock<Mutex<ContentionLogGate>> =
    LazyLock::new(|| Mutex::new(ContentionLogGate::default()));

fn record_vt_contention_log(target: &str) -> ContentionLogDecision {
    VT_CONTENTION_LOG
        .lock()
        .unwrap_or_else(|p| p.into_inner())
        .record(target, Instant::now())
}

fn clear_vt_contention_log(target: &str) {
    VT_CONTENTION_LOG
        .lock()
        .unwrap_or_else(|p| p.into_inner())
        .clear(target);
}

static SOCK_COUNTER: AtomicU64 = AtomicU64::new(0);

/// Monotonic base for chunk-arrival timestamps. The reader stamps each chunk's
/// arrival against this (millis), and the TUI capture worker reads the deltas
/// via [`VtChannel::chunk_timing`] to drive its repaint-quiescence debounce.
static CHUNK_CLOCK: LazyLock<Instant> = LazyLock::new(Instant::now);

fn chunk_now_ms() -> u64 {
    CHUNK_CLOCK.elapsed().as_millis() as u64
}

/// This process's identity in the cross-process VT-owner lock. Per-process
/// (not per-channel): one process never fights itself (the registry dedups),
/// so the lock only needs to distinguish processes.
fn vt_owner_id() -> String {
    format!("pid-{}", std::process::id())
}

/// A `(Mutex, Condvar)` pair an in-process poller parks on. Registered via
/// [`VtChannel::set_change_wakeup`]; the reader thread pokes it after every
/// grid change (and on death) so the poller samples the moment output lands
/// instead of after the remainder of a fixed poll interval.
pub(crate) type ChangeWakeup = Arc<(Mutex<()>, Condvar)>;

/// Poke a registered change wakeup, if any. The slot lock is held only to
/// clone the pair; the pair's own mutex is then taken so the notify
/// serializes with a parker between its `lock` and `wait` (otherwise the
/// wake could fire into the gap and be lost).
fn notify_change_wakeup(slot: &Mutex<Option<ChangeWakeup>>) {
    let pair = match slot.lock() {
        Ok(guard) => guard.clone(),
        Err(_) => None,
    };
    if let Some(pair) = pair {
        if let Ok(_g) = pair.0.lock() {
            pair.1.notify_one();
        }
    }
}

/// Lines of scrollback the grid keeps, and how much history the seed pulls from
/// the pane. Matches tmux's default `history-limit` so a freshly armed channel
/// (e.g. after switching away from a session and back) has the pane's history
/// immediately, not just the visible screen.
pub(crate) const SCROLLBACK_LINES: usize = 2000;

fn lookup(session: &str) -> Option<Arc<VtChannel>> {
    REGISTRY
        .lock()
        .unwrap_or_else(|p| p.into_inner())
        .get(session)
        .and_then(Weak::upgrade)
}

fn lookup_osc52(session: &str) -> Option<Arc<Osc52Channel>> {
    OSC52_REGISTRY
        .lock()
        .unwrap_or_else(|p| p.into_inner())
        .get(session)
        .and_then(Weak::upgrade)
}

/// If `session` has a *live* armed channel, return its current cursor-key mode
/// (DECCKM): `Some(true)` = application cursor keys (`ESC O A`), `Some(false)` =
/// normal (`ESC [ A`). `None` means no channel is armed, or its forwarder has
/// disconnected. Presence of `Some` is the single-writer signal: while live,
/// ALL pane input must go through [`try_send_input`] (never `send-keys`), so
/// the two writers don't interleave. Gating on liveness means a dead channel
/// reports `None` and input falls back to `send-keys` rather than vanishing.
pub(crate) fn input_mode(session: &str) -> Option<bool> {
    lookup(session)
        .filter(|c| c.is_alive())
        .map(|c| c.application_cursor())
}

/// Deliver raw `bytes` to `session`'s pane via its channel. Returns `true` if
/// written, `false` if no channel is armed or the forwarder hasn't connected.
pub fn try_send_input(session: &str, bytes: &[u8]) -> bool {
    lookup(session)
        .map(|c| c.write_input(bytes))
        .unwrap_or(false)
}

/// Immediately notify any live VT channel for `session` that tmux just resized
/// its pane to `(cols, rows)` so the parser reseeds and wakes the capture
/// worker right away instead of waiting up to 1s for `reconcile_grid`.
pub(crate) fn notify_resized(session: &str, cols: u16, rows: u16) {
    if cols == 0 || rows == 0 {
        return;
    }
    if let Some(ch) = lookup(session) {
        ch.apply_known_resize(cols, rows);
    }
}

/// Single-quote a path for the `/bin/sh -c` line `tmux pipe-pane` runs.
fn sh_quote(s: &str) -> String {
    format!("'{}'", s.replace('\'', r"'\''"))
}

/// The pane's geometry AND cursor in one `display-message` fork:
/// `(pane_width, pane_height, cursor_x, cursor_y)`, the cursor 0-based in
/// visible-screen coordinates (the space `assemble_seed_stream`'s CUP uses).
///
/// Folded into the geometry probe rather than run as a second fork because
/// [`VtChannel::reconcile_grid`] needs both on the same once-a-second budget:
/// the cursor is its drift detector and the geometry is its resize trigger.
fn pane_size_cursor(target: &str) -> Option<(u16, u16, u16, u16)> {
    let out = crate::tmux::tmux_command()
        .args([
            "display-message",
            "-p",
            "-t",
            target,
            "-F",
            "#{pane_width} #{pane_height} #{cursor_x} #{cursor_y}",
        ])
        .output()
        .ok()?;
    if !out.status.success() {
        return None;
    }
    parse_size_cursor(&String::from_utf8_lossy(&out.stdout))
}

/// Parse the four whitespace-separated fields `pane_size_cursor` asks tmux for.
/// Split out of the fork so the failure modes are testable: a pane that vanished
/// mid-probe, or a tmux that could not resolve a format, yields a short or
/// non-numeric line, and this must report `None` rather than a partial tuple.
/// A half-read cursor would look like drift to `reconcile_step` and reseed the
/// grid once a second, which is the flicker the drift detector exists to avoid.
fn parse_size_cursor(raw: &str) -> Option<(u16, u16, u16, u16)> {
    let mut it = raw.split_whitespace();
    let w = it.next()?.parse().ok()?;
    let h = it.next()?.parse().ok()?;
    let cx = it.next()?.parse().ok()?;
    let cy = it.next()?.parse().ok()?;
    Some((w, h, cx, cy))
}

/// What one [`VtChannel::reconcile_grid`] pass should do.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum GridReconcile {
    /// Grid agrees with the pane; clear any armed drift.
    InSync,
    /// Geometry changed: adopt the new size and reseed.
    Resize,
    /// Cursor disagrees for the first time. Remember the generation it was seen
    /// at; a racing probe resolves itself by the next pass.
    ArmDrift,
    /// Cursor still disagrees a full pass later with no output in between, so
    /// the grid is genuinely diverged from tmux. Reseed.
    Reseed,
}

/// Decide what a reconcile pass does, given the pane as tmux reports it, the
/// grid's own geometry and cursor, the grid generation a drift was first armed
/// at (`pending`), and the current generation.
///
/// Geometry wins: a resize reseeds anyway, so there is no point ruling on a
/// cursor that the reflow is about to move.
///
/// The cursor check exists because nothing else resyncs the grid. `pipe-pane`
/// is a one-way byte stream with no acknowledgement, so any byte the grid
/// misses (or applies twice) is a permanent divergence, and before this the
/// only reseed was on a size change: a pane that never resized stayed wrong
/// indefinitely.
///
/// Confirming across two passes is what keeps it from firing on a race. The
/// probe is a fork, so a pane that emits output between the grid's last applied
/// chunk and the probe legitimately reports a cursor the grid has not reached
/// yet. `grid_gen` is the discriminator: it is bumped by every parsed chunk, so
/// an unchanged generation across two passes a second apart means the grid took
/// no output, and pipe-pane delivers every byte tmux wrote, so the pane emitted
/// none either. A cursor that still disagrees under those conditions cannot be
/// explained by a race. Streaming output keeps bumping the generation and so
/// never reaches `Reseed`, which is what stops a busy full-screen agent from
/// reseeding (and flickering) once a second.
fn reconcile_step(
    tmux: (u16, u16, u16, u16),
    grid: (u16, u16, u16, u16),
    pending: Option<u64>,
    grid_gen: u64,
) -> GridReconcile {
    let (tw, th, tcx, tcy) = tmux;
    let (gw, gh, gcx, gcy) = grid;
    if (tw, th) != (gw, gh) {
        return GridReconcile::Resize;
    }
    // Compare the last column as one bucket. tmux reports `cursor_x ==
    // pane_width` while a wrap is pending, and so does the grid *while
    // streaming*, but the seed's absolute CUP goes through vt100's `set_pos`,
    // which clamps the column to `cols - 1`. A pane parked at a pending wrap
    // therefore reads as a drift that reseeding can never clear, so an
    // unclamped comparison reseeds every other pass for as long as the pane is
    // viewed. The cost is missing a genuine one-column drift at the right
    // edge, which the next chunk of output moves off that column anyway.
    let last_col = tw.saturating_sub(1);
    if (tcx.min(last_col), tcy) == (gcx.min(last_col), gcy) {
        return GridReconcile::InSync;
    }
    match pending {
        Some(gen) if gen == grid_gen => GridReconcile::Reseed,
        _ => GridReconcile::ArmDrift,
    }
}

/// The pane state a seed needs that `capture-pane -e` can't carry: the terminal
/// modes the wheel-forward / scroll logic keys off, plus the real cursor
/// position and DECTCEM (show/hide) flag. `capture-pane` returns cell text and
/// SGR only, so without these the seeded parser has default modes and its cursor
/// stranded wherever the last replayed glyph ended (issue #2902).
///
/// `PartialEq` is the seed's race guard: `capture_seed_snapshot` probes this
/// state before and after the `capture-pane` fork and retries while the two
/// disagree, so a pane that scrolled, moved its cursor, or flipped screens
/// mid-seed can't stamp a stale position into the fresh grid. `history_size`
/// and `pane_height` exist for that comparison alone, mirroring the drift
/// fields `merge_cursor_probes` trusts on the legacy capture path.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
struct PaneSeedState {
    alt: bool,
    mouse: bool,
    mouse_sgr: bool,
    /// `#{mouse_all_flag}`: any-event tracking (DEC 1003), which the hover
    /// forwarding keys off (#2904).
    mouse_all: bool,
    /// Cursor column / row in the pane's *visible-screen* coordinates (0-based),
    /// straight from tmux `#{cursor_x}` / `#{cursor_y}`.
    cursor_x: u16,
    cursor_y: u16,
    /// `#{cursor_flag}`: whether the app is showing the hardware cursor.
    cursor_visible: bool,
    /// `#{keypad_cursor_flag}`: DECCKM (application cursor keys). Without
    /// this seed, a channel armed while an app is already in
    /// application-cursor mode (vim, a full-screen agent) encodes arrows as
    /// `ESC [ A` instead of `ESC O A` until the app happens to re-emit the
    /// mode, and arrow keys misbehave in the meantime.
    app_cursor: bool,
    /// `#{history_size}`: scroll detector for the pre/post agreement check. A
    /// pane that scrolled between the probes grew its history, even when the
    /// cursor stayed pinned to the same bottom row.
    history_size: u32,
    /// `#{pane_height}`: resize detector for the same check; a resize mid-seed
    /// invalidates the coordinate space `cursor_y` was reported in.
    pane_height: u16,
    /// `#{pane_width}`: the other resize axis. A width-only resize rewraps the
    /// pane content, so a body captured before it pairs with stale geometry
    /// even when height, history, and cursor all happen to compare equal.
    pane_width: u16,
}

/// The `display-message` format both seed probes share. Field order matches
/// [`parse_seed_state`].
const SEED_STATE_FMT: &str = "#{alternate_on} #{mouse_any_flag} #{mouse_sgr_flag} #{mouse_all_flag} #{cursor_x} #{cursor_y} #{cursor_flag} #{keypad_cursor_flag} #{history_size} #{pane_height} #{pane_width}";

/// Parse one [`SEED_STATE_FMT`] line. Missing or malformed fields fall back to
/// the same defaults the old single-probe parser used, so a truncated line
/// still yields a usable (if conservative) state.
fn parse_seed_state(line: &str) -> PaneSeedState {
    let mut it = line.split_whitespace();
    let alt = it.next().map(|f| f != "0").unwrap_or(false);
    let mouse = it.next().map(|f| f != "0").unwrap_or(false);
    let mouse_sgr = it.next().map(|f| f != "0").unwrap_or(false);
    let mouse_all = it.next().map(|f| f != "0").unwrap_or(false);
    let cursor_x = it.next().and_then(|f| f.parse().ok()).unwrap_or(0);
    let cursor_y = it.next().and_then(|f| f.parse().ok()).unwrap_or(0);
    let cursor_visible = it.next().map(|f| f != "0").unwrap_or(true);
    let app_cursor = it.next().map(|f| f != "0").unwrap_or(false);
    let history_size = it.next().and_then(|f| f.parse().ok()).unwrap_or(0);
    let pane_height = it.next().and_then(|f| f.parse().ok()).unwrap_or(0);
    let pane_width = it.next().and_then(|f| f.parse().ok()).unwrap_or(0);
    PaneSeedState {
        alt,
        mouse,
        mouse_sgr,
        mouse_all,
        cursor_x,
        cursor_y,
        cursor_visible,
        app_cursor,
        history_size,
        pane_height,
        pane_width,
    }
}

/// Query the pane's seed state in one `display-message` round-trip (the live
/// path is fork-sensitive, #2822, so modes and cursor share a single call).
fn pane_seed_state(target: &str) -> Option<PaneSeedState> {
    let out = crate::tmux::tmux_command()
        .args(["display-message", "-p", "-t", target, "-F", SEED_STATE_FMT])
        .output()
        .ok()?;
    if !out.status.success() {
        return None;
    }
    Some(parse_seed_state(&String::from_utf8_lossy(&out.stdout)))
}

/// Translate bare LF to CRLF so `capture-pane` seed rows (LF-separated) each
/// start at column 0 in the parser instead of staircasing off the previous
/// row's end column. An existing CR is left alone, so a stream that already
/// uses CRLF is unchanged. `capture-pane` never emits CR, so in practice this
/// just inserts one before each LF.
fn lf_to_crlf(raw: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(raw.len() + raw.len() / 40 + 8);
    let mut prev = 0u8;
    for &b in raw {
        if b == b'\n' && prev != b'\r' {
            out.push(b'\r');
        }
        out.push(b);
        prev = b;
    }
    out
}

/// (Re)build `parser` from tmux's authoritative `capture-pane` at `cols`x`rows`,
/// resetting any prior content. `pipe-pane` carries only the app's incremental
/// output, never tmux's reflow, so on a resize a grid that merely `set_size`d
/// itself would keep its pre-resize layout while the app reprints onto it,
/// duplicating the prompt and stranding the cursor on the wrong row (the app
/// may never emit anything else, so the divergence is permanent). Rebuilding
/// from `capture-pane` re-syncs the grid to tmux exactly.
///
/// The seed is rendered content (`capture-pane -e`), so it carries no DEC
/// private-mode SETs, no cursor position, and no DECTCEM state. The pane's
/// modes, cursor, and hide flag come from [`capture_seed_snapshot`] and are
/// woven into the byte stream by [`assemble_seed_stream`].
fn seed_parser(
    target: &str,
    parser: &Mutex<vt100::Parser>,
    app_cursor: &AtomicBool,
    grid_gen: &AtomicU64,
    seed_epoch: &AtomicU64,
    cols: u16,
    rows: u16,
) -> bool {
    let Some(stream) = capture_seed_stream(target, rows) else {
        return false;
    };
    swap_seeded_parser(
        parser, app_cursor, grid_gen, seed_epoch, None, None, &stream, cols, rows,
    )
}

/// Capture the pane and weave its modes and cursor into one replayable byte
/// stream, or `None` when the pane could not be captured. Split from the swap
/// so a caller can bracket the (forking, multi-millisecond) capture with the
/// generation check `swap_seeded_parser` needs.
fn capture_seed_stream(target: &str, rows: u16) -> Option<Vec<u8>> {
    let (body, state) = capture_seed_snapshot(target)?;
    Some(assemble_seed_stream(&body, &state, rows))
}

/// Check whether the unix socket backing `pipe-pane` currently has unread pane
/// output buffered in the kernel receive queue (`FIONREAD > 0`). Uses a
/// non-blocking ioctl on a cloned descriptor so `write_input` is never blocked
/// across a capture. Returns `false` if the query is unavailable.
fn stream_has_unread_bytes(stream: &UnixStream) -> bool {
    let mut avail: libc::c_int = 0;
    // SAFETY: `FIONREAD` takes a pointer to a `c_int` and does not retain it.
    // Cast with `as _` because `libc::FIONREAD` is `c_ulong` on macOS and
    // `c_int` on some Linux libc targets while `ioctl` takes `Ioctl`.
    #[allow(clippy::unnecessary_cast)]
    let rc = unsafe { libc::ioctl(stream.as_raw_fd(), libc::FIONREAD as _, &mut avail) };
    rc == 0 && avail > 0
}

/// Replace `parser` with a fresh grid built from `stream`, unless the reader
/// applied a chunk since generation `since` or unread bytes are already sitting
/// in the pipe socket waiting to be replayed.
///
/// The guard is the ordering boundary between the snapshot and `pipe-pane`
/// consumption (#3617, #3759). `capture_seed_stream` forks tmux, so `run_reader`
/// can take the parser lock first and apply a chunk that the snapshot (taken
/// before it) does not contain, or unread bytes in the socket may replay onto
/// the freshly seeded cursor and shift subsequent relative moves. Because
/// `run_reader` bumps `grid_gen` while still holding this lock, a generation
/// that still reads `since` with an empty socket receive queue proves no live
/// output is racing the swap.
///
/// `since` of `None` swaps unconditionally, for callers whose current grid is
/// stale by definition (the initial seed, and the post-resize reflow).
#[allow(clippy::too_many_arguments)]
fn swap_seeded_parser(
    parser: &Mutex<vt100::Parser>,
    app_cursor: &AtomicBool,
    grid_gen: &AtomicU64,
    seed_epoch: &AtomicU64,
    since: Option<u64>,
    pipe_probe: Option<&UnixStream>,
    stream: &[u8],
    cols: u16,
    rows: u16,
) -> bool {
    let Ok(mut p) = parser.lock() else {
        return false;
    };
    if since.is_some_and(|g| g != grid_gen.load(Ordering::Relaxed)) {
        return false;
    }
    if since.is_some() && pipe_probe.is_some_and(stream_has_unread_bytes) {
        return false;
    }
    // Guard against vt100 0.16's 1-row wrap underflow panic (`rows.max(2)`).
    *p = vt100::Parser::new(rows.max(2), cols.max(1), SCROLLBACK_LINES);
    p.process(stream);
    app_cursor.store(p.screen().application_cursor(), Ordering::Relaxed);
    seed_epoch.fetch_add(1, Ordering::Relaxed);
    grid_gen.fetch_add(1, Ordering::Relaxed);
    true
}

/// How many times [`capture_seed_snapshot`] re-runs the probe/capture/probe
/// round before settling for its last (possibly raced) snapshot. Each retry
/// costs two forks plus a short settle sleep, and only fires while the pane is
/// actively changing under the seed, so the bound is about capping seed latency
/// on a pane that streams continuously, not about a steady state.
const SEED_PROBE_ATTEMPTS: usize = 3;

/// Pause between disagreeing seed attempts, letting a mid-flight burst (a
/// clear-then-reprint, an alt-screen flip) finish before the re-probe.
const SEED_RETRY_SETTLE: Duration = Duration::from_millis(5);

/// One `capture-pane -e` body plus a [`PaneSeedState`] that is KNOWN to
/// describe the same instant, or `None` when the pane is gone.
///
/// The state probe and the capture are separate tmux commands, and tmux
/// processes pane output between them: a seed taken while the pane streams,
/// clears, or flips the alternate screen would otherwise pair a stale cursor
/// (or screen-mode prefix) with newer cells, and `cursor_from_screen` stamps
/// the seeded position `position_reliable`, so the misplaced caret sticks
/// until the next output chunk moves it (the legacy capture path documents
/// this same race at ~100% of frames against a fast-scrolling pane, which is
/// why `capture_pane_with_cursor` double-probes). Guard the seed the same way:
/// probe, then run the capture and a second probe in ONE tmux invocation, and
/// accept the snapshot only when the two probes agree. On disagreement retry
/// after a short settle; a pane still changing after the last attempt seeds
/// from the final snapshot (its post-probe rode the same fork as the capture,
/// so it is the tightest pairing available, and the next live chunk heals any
/// residue).
fn capture_seed_snapshot(target: &str) -> Option<(Vec<u8>, PaneSeedState)> {
    let seed_start = format!("-{SCROLLBACK_LINES}");
    let mut last: Option<(Vec<u8>, PaneSeedState)> = None;
    for attempt in 0..SEED_PROBE_ATTEMPTS {
        if attempt > 0 {
            std::thread::sleep(SEED_RETRY_SETTLE);
        }
        // A failure mid-retry (pane vanished, fork error, half-run chain)
        // breaks to the tail rather than discarding an earlier attempt's
        // snapshot: every `last` is a self-consistent (body, probe) pair, and
        // seeding from it beats leaving the grid blank.
        let Some(pre) = pane_seed_state(target) else {
            break;
        };
        // The alternate screen has no scrollback, so only the normal buffer
        // pulls history (`-S`); the pane keeps that history across re-arms.
        // `-N` keeps trailing bg-styled fills (a modal backdrop painted as
        // full-width styled spaces) so the seeded grid renders them the same
        // way live chunks do (#3336).
        let mut args = vec!["capture-pane", "-t", target, "-p", "-e", "-N"];
        if !pre.alt {
            args.extend_from_slice(&["-S", &seed_start]);
        }
        args.extend_from_slice(&[
            ";",
            "display-message",
            "-p",
            "-t",
            target,
            "-F",
            SEED_STATE_FMT,
        ]);
        let Ok(out) = crate::tmux::tmux_command().args(&args).output() else {
            break;
        };
        if !out.status.success() {
            break;
        }
        let (body, probe_line) = split_seed_capture(&out.stdout);
        // A chained invocation can exit 0 with the display-message half
        // silently dropped (the pane died between the sub-commands), leaving
        // the capture's last row where the probe belongs; feeding pane content
        // into the state parser would fabricate modes and a cursor.
        if !is_probe_line(probe_line) {
            break;
        }
        let post = parse_seed_state(probe_line);
        let agreed = pre == post;
        last = Some((body.to_vec(), post));
        if agreed {
            return last;
        }
    }
    if last.is_some() {
        tracing::debug!(
            %target,
            attempts = SEED_PROBE_ATTEMPTS,
            "vt seed: bracketing probes never agreed; seeding from last snapshot"
        );
    }
    last
}

/// Whether a chained-output line is plausibly the [`SEED_STATE_FMT`] probe
/// rather than a swallowed capture row: the probe's exact field count, every
/// token numeric. Guards the one hole in the chained transport, verified
/// against tmux 3.6: the invocation exits 0 even when its `display-message`
/// half silently fails (the pane died between the sub-commands), so status
/// alone cannot prove the probe line is present.
fn is_probe_line(line: &str) -> bool {
    let expected = SEED_STATE_FMT.split_whitespace().count();
    let mut tokens = 0usize;
    for tok in line.split_whitespace() {
        if tok.bytes().any(|b| !b.is_ascii_digit()) {
            return false;
        }
        tokens += 1;
    }
    tokens == expected
}

/// Split a chained `capture-pane ; display-message` output into the capture
/// body and the trailing probe line. The probe is the LAST line; everything
/// before it (including its own trailing newline, which
/// [`strip_trailing_row_terminator`] later drops) is the verbatim capture
/// body, so blank padded rows survive the split byte-for-byte.
fn split_seed_capture(raw: &[u8]) -> (&[u8], &str) {
    let trimmed = raw.strip_suffix(b"\n").unwrap_or(raw);
    match trimmed.iter().rposition(|&b| b == b'\n') {
        Some(idx) => (
            &trimmed[..=idx],
            std::str::from_utf8(&trimmed[idx + 1..]).unwrap_or(""),
        ),
        // Single line: no body, just the probe.
        None => (b"", std::str::from_utf8(trimmed).unwrap_or("")),
    }
}

/// Assemble the byte stream that seeds a fresh parser from a `capture-pane -e`
/// body plus the pane's queried [`PaneSeedState`]. Pure (no tmux), so the
/// coordinate mapping is unit-testable.
///
/// Order matters: the DEC private-mode SETs come first (the body carries none),
/// then the CRLF-normalised body (capture-pane joins rows with bare LF; the
/// parser needs CR to reset the column or each row staircases), then an
/// absolute CUP and the DECTCEM show/hide.
///
/// The body is fed faithfully, including the blank rows capture-pane pads out to
/// the full pane height, so the parser's visible screen is a pixel-for-pixel
/// replica of the pane. Only the single trailing line terminator is dropped:
/// with it, the final `\n` would push the whole screen up one row (the top row
/// scrolls into history) and misplace every cell. Because the visible screen is
/// faithful, the CUP is a plain 1-based `#{cursor_y}` / `#{cursor_x}`, which
/// addresses the visible screen regardless of how much scrollback sits behind
/// it (that is the coordinate space tmux reports the cursor in). Without this,
/// the parser's cursor lands after the last replayed glyph, bottom-right for a
/// full-screen app, until the first live chunk carries the app's own escapes
/// (issue #2902).
/// Map tmux's 0-based visible `cursor_y` onto a grid of `grid_rows` rows when
/// the capture was taken at `pane_height` (#3831).
///
/// When heights agree (or `pane_height` is unknown), this is simply `cursor_y`
/// clamped to the grid. When a reseed races a resize and the capture carries a
/// different height than `grid_rows`, surplus rows scrolled off the top of the
/// shorter grid, so anchoring from the bottom keeps the cursor on the same
/// logical row the capture actually filled.
fn seeded_cursor_row(cursor_y: u16, pane_height: u16, grid_rows: u16) -> u16 {
    let max_row = grid_rows.saturating_sub(1);
    if pane_height == 0 || pane_height == grid_rows {
        return cursor_y.min(max_row);
    }
    let from_bottom = pane_height.saturating_sub(1).saturating_sub(cursor_y);
    max_row.saturating_sub(from_bottom)
}

fn assemble_seed_stream(body: &[u8], state: &PaneSeedState, rows: u16) -> Vec<u8> {
    let mut out: Vec<u8> = Vec::with_capacity(body.len() + 32);
    if state.alt {
        out.extend_from_slice(b"\x1b[?1049h");
    }
    // Any-event tracking (1003) subsumes plain button tracking (1000); replay
    // whichever the app actually asked for so the grid's mode round-trips.
    if state.mouse_all {
        out.extend_from_slice(b"\x1b[?1003h");
    } else if state.mouse {
        out.extend_from_slice(b"\x1b[?1000h");
    }
    if state.mouse_sgr {
        out.extend_from_slice(b"\x1b[?1006h");
    }
    // DECCKM: seed application-cursor mode so arrow keys encode correctly
    // (`ESC O A`) from the first keystroke after arming, instead of waiting
    // for the app to re-emit the mode. `seed_parser` reads the resulting
    // `application_cursor()` off the parser into the channel's `app_cursor`,
    // which is what the input path keys off.
    if state.app_cursor {
        out.extend_from_slice(b"\x1b[?1h");
    }
    out.extend_from_slice(&lf_to_crlf(strip_trailing_row_terminator(body)));
    // Reset SGR after replaying the captured rows: bottom status bars (e.g.
    // Antigravity's `\x1b[2m · Gemini ...` or `\x1b[90m───` dividers) often
    // end with dim/gray attributes still active. Jumping the cursor back into
    // the prompt without resetting leaves `vt100::Parser`'s pen stuck in gray,
    // causing the first character typed after arm/resync/resize to render gray.
    out.extend_from_slice(b"\x1b[0m");
    // 1-based CUP in visible-screen coordinates, mapped onto the grid height
    // so a capture that raced a resize still places the cursor on the row the
    // capture actually filled.
    let cy = seeded_cursor_row(state.cursor_y, state.pane_height, rows) + 1;
    let cx = state.cursor_x + 1;
    out.extend_from_slice(format!("\x1b[{cy};{cx}H").as_bytes());
    out.extend_from_slice(if state.cursor_visible {
        b"\x1b[?25h"
    } else {
        b"\x1b[?25l"
    });
    out
}

/// Drop the single trailing line terminator (`\n` or `\r\n`) from a
/// `capture-pane` body. capture-pane terminates every row it emits, so the last
/// row carries a trailing newline that, if fed, scrolls the whole screen up one
/// row. The blank rows capture-pane pads the body with are kept: they hold the
/// visible screen at its true position so the seeded cursor's absolute row lands
/// on the right cell.
fn strip_trailing_row_terminator(raw: &[u8]) -> &[u8] {
    match raw.split_last() {
        Some((b'\n', rest)) => match rest.split_last() {
            Some((b'\r', rest2)) => rest2,
            _ => rest,
        },
        _ => raw,
    }
}

/// `pipe-pane -I` (input injection) landed in tmux 2.8, and a dead-pane write
/// crash was fixed in 3.4, so we require >= 3.4 before arming a channel. Older
/// tmux (or a `tmux -V` we can't parse) falls back to the capture path. Cached:
/// the server version doesn't change under a running aoe.
fn tmux_supports_pipe_pane_io() -> bool {
    static SUPPORTED: LazyLock<bool> = LazyLock::new(|| {
        let Ok(out) = crate::tmux::tmux_command().arg("-V").output() else {
            return false;
        };
        let v = String::from_utf8_lossy(&out.stdout);
        // e.g. "tmux 3.6", "tmux 3.4a", "tmux next-3.5".
        let digits: String = v
            .trim()
            .trim_start_matches(|c: char| !c.is_ascii_digit())
            .chars()
            .take_while(|c| c.is_ascii_digit() || *c == '.')
            .collect();
        let mut parts = digits.split('.');
        let major: u32 = parts.next().and_then(|s| s.parse().ok()).unwrap_or(0);
        let minor: u32 = parts.next().and_then(|s| s.parse().ok()).unwrap_or(0);
        (major, minor) >= (3, 4)
    });
    *SUPPORTED
}

fn cursor_from_screen(screen: &vt100::Screen, rows: u16, cols: u16) -> PaneCursor {
    let (y, x) = screen.cursor_position();
    PaneCursor {
        x,
        y,
        visible: !screen.hide_cursor(),
        pane_height: rows,
        // Default; `sample` overrides this with the real scrollback depth.
        history_size: 0,
        pane_width: cols,
        alternate_on: screen.alternate_screen(),
        mouse_tracking: screen.mouse_protocol_mode() != vt100::MouseProtocolMode::None,
        mouse_sgr: screen.mouse_protocol_encoding() == vt100::MouseProtocolEncoding::Sgr,
        mouse_all: screen.mouse_protocol_mode() == vt100::MouseProtocolMode::AnyMotion,
        // Authoritative: the cursor is read straight from the owned grid, not
        // probed against a racing capture, so it is always trustworthy.
        position_reliable: true,
        // The grid is pane 0's alone. `capture_composited_over_grid` sets this
        // when it splices that grid into a composited window.
        composite_pane0: None,
    }
}

/// Snapshot of a `vt100::Cell`'s visual SGR attributes. Stored by value so
/// [`row_to_ansi_upto`] compares consecutive cells without allocating a single
/// `String` or `Vec` on the common run-length path.
#[derive(Clone, Copy, PartialEq, Eq)]
struct CellStyle {
    bold: bool,
    dim: bool,
    italic: bool,
    underline: bool,
    inverse: bool,
    fg: vt100::Color,
    bg: vt100::Color,
}

impl CellStyle {
    fn from_cell(cell: &vt100::Cell) -> Self {
        Self {
            bold: cell.bold(),
            dim: cell.dim(),
            italic: cell.italic(),
            underline: cell.underline(),
            inverse: cell.inverse(),
            fg: cell.fgcolor(),
            bg: cell.bgcolor(),
        }
    }

    fn has_style(self) -> bool {
        self.bold
            || self.dim
            || self.italic
            || self.underline
            || self.inverse
            || !matches!(self.fg, vt100::Color::Default)
            || !matches!(self.bg, vt100::Color::Default)
    }
}

/// Whether a cell carries any non-default styling (intensity, italic,
/// underline, inverse, or a non-default fg/bg colour). A blank-but-styled cell
/// is still visible: a background fill that runs to the edge of a row (a status
/// bar, a selection) has no glyph yet must be drawn.
fn cell_has_style(cell: &vt100::Cell) -> bool {
    CellStyle::from_cell(cell).has_style()
}

/// Append the SGR parameters for one `vt100::Color` (foreground when `bg` is
/// false, background when true) directly into `out`, separating from earlier
/// parameters when `*wrote_any` is true.
fn write_color_params(out: &mut String, wrote_any: &mut bool, color: vt100::Color, bg: bool) {
    use std::fmt::Write as _;
    let sep = |out: &mut String, wrote_any: &mut bool| {
        if *wrote_any {
            out.push(';');
        } else {
            *wrote_any = true;
        }
    };
    match color {
        vt100::Color::Default => {}
        vt100::Color::Idx(n) if n < 8 => {
            sep(out, wrote_any);
            let _ = write!(out, "{}", u16::from(n) + if bg { 40 } else { 30 });
        }
        vt100::Color::Idx(n) if n < 16 => {
            sep(out, wrote_any);
            let _ = write!(out, "{}", u16::from(n - 8) + if bg { 100 } else { 90 });
        }
        vt100::Color::Idx(n) => {
            sep(out, wrote_any);
            let _ = write!(out, "{};5;{}", if bg { 48 } else { 38 }, n);
        }
        vt100::Color::Rgb(r, g, b) => {
            sep(out, wrote_any);
            let _ = write!(out, "{};2;{};{};{}", if bg { 48 } else { 38 }, r, g, b);
        }
    }
}

/// Write the SGR escape that reproduces `style` directly into `out` (nothing
/// for a default/unstyled cell), with zero intermediate heap allocations.
fn write_cell_sgr(out: &mut String, style: CellStyle) {
    if !style.has_style() {
        return;
    }
    out.push_str("\x1b[");
    let mut wrote_any = false;
    let mut push_code = |code: &str| {
        if wrote_any {
            out.push(';');
        } else {
            wrote_any = true;
        }
        out.push_str(code);
    };
    if style.bold {
        push_code("1");
    }
    if style.dim {
        push_code("2");
    }
    if style.italic {
        push_code("3");
    }
    if style.underline {
        push_code("4");
    }
    if style.inverse {
        push_code("7");
    }
    write_color_params(out, &mut wrote_any, style.fg, false);
    write_color_params(out, &mut wrote_any, style.bg, true);
    out.push('m');
}

/// Serialise one visible grid row to ANSI by walking its cells directly:
/// explicit SGR plus a literal character (or a space for a blank cell). vt100's
/// own `rows_formatted` encodes runs of blank cells as cursor-movement
/// (`ESC [ n C`) and erase-char (`ESC [ n X`) sequences. `ansi_to_tui`, the
/// downstream consumer that turns this string into a ratatui `Text`, ignores
/// cursor movement, so every gap of padding collapsed and aligned TUIs rendered
/// with their spaces stripped (#2433 regression). Emitting literal spaces keeps
/// the column layout intact while preserving colour and intensity.
#[cfg(test)]
fn row_to_ansi(screen: &vt100::Screen, row: u16, cols: u16) -> String {
    let last = row_last_col(screen, row, cols);
    row_to_ansi_upto(screen, row, last)
}

/// Columns of `row` that carry content, i.e. the trim point past which only
/// *unstyled* blank cells remain. Mirrors `capture-pane`'s trailing-space trim
/// so a row never carries a full width of padding into ratatui's wrapper. A
/// trailing blank that carries styling (a background fill running to the edge)
/// counts as content: it is drawn as a coloured space, exactly as a mid-row
/// styled blank already is.
///
/// The count is in display COLUMNS, not cells, so a trailing wide glyph
/// contributes both of the columns it occupies. Its continuation cell carries no
/// contents and, unstyled, no style either, so advancing by one per occupied
/// cell would under-count by one and leave
/// [`capture_rows_padded`] appending a space to a row that already fills its
/// pane, shifting every pane to its right by a column.
fn row_last_col(screen: &vt100::Screen, row: u16, cols: u16) -> u16 {
    let mut last = 0u16;
    for col in 0..cols {
        if let Some(cell) = screen.cell(row, col) {
            if cell.has_contents() || cell_has_style(cell) {
                let width = if cell.is_wide() { 2 } else { 1 };
                last = col.saturating_add(width).min(cols);
            }
        }
    }
    last
}

/// Append columns `0..last` of `row` directly into `out`.
fn write_row_to_ansi_upto(out: &mut String, screen: &vt100::Screen, row: u16, last: u16) {
    let mut cur_style: Option<CellStyle> = None;
    let mut col = 0u16;
    while col < last {
        let Some(cell) = screen.cell(row, col) else {
            out.push(' ');
            col += 1;
            continue;
        };
        // Normal wide characters advance `col += 2` from the lead cell, so
        // landing directly on a continuation cell means the lead cell was
        // overwritten; emit a space to keep column widths aligned.
        if cell.is_wide_continuation() {
            let style = CellStyle::from_cell(cell);
            if cur_style != Some(style) {
                out.push_str("\x1b[0m");
                write_cell_sgr(out, style);
                cur_style = Some(style);
            }
            out.push(' ');
            col += 1;
            continue;
        }
        let style = CellStyle::from_cell(cell);
        if cur_style != Some(style) {
            // Reset first so a previous cell's attributes never bleed into this
            // one, then apply this cell's own (possibly empty) escape.
            out.push_str("\x1b[0m");
            write_cell_sgr(out, style);
            cur_style = Some(style);
        }
        if cell.has_contents() {
            out.push_str(cell.contents());
        } else {
            out.push(' ');
        }
        col += if cell.is_wide() { 2 } else { 1 };
    }
}

/// Serialise columns `0..last` of `row`. Split out of [`row_to_ansi`] so the
/// pane compositor can ask for a row rendered to its pane's full width rather
/// than to the trim point.
fn row_to_ansi_upto(screen: &vt100::Screen, row: u16, last: u16) -> String {
    let mut out = String::with_capacity(usize::from(last));
    write_row_to_ansi_upto(&mut out, screen, row, last);
    out
}

/// Render `raw` (one pane's `capture-pane -e -p` output) as exactly `rows`
/// ANSI rows, each padded with spaces to `cols` display columns.
///
/// The compositor splices panes side by side by *concatenating* their rows, so
/// unlike the single-pane preview path every row must occupy its pane's full
/// width: a trimmed row would let the next pane's first column slide left into
/// the gap. Going through a `vt100::Parser` rather than splitting the bytes on
/// newlines is what makes that safe, because a row's escape sequences are
/// resolved into cells before they are re-serialised, so no SGR state can leak
/// across a pane boundary into its neighbour.
pub(crate) fn capture_rows_padded(raw: &[u8], cols: u16, rows: u16) -> Vec<String> {
    let cols = cols.max(1);
    let rows = rows.max(1);
    // Parse at two rows minimum, then read back only the pane's real height.
    // vt100 0.16 underflows (panics) whenever content wraps on a ONE-row grid,
    // regardless of scrollback, and `resize-pane -y 1` makes that a layout a
    // user can actually produce. Captured content is already wrapped to the
    // pane's width so it normally fits exactly; this keeps a stale geometry
    // (the pane resized between the probe and the capture) from taking down
    // the render thread.
    let mut parser = vt100::Parser::new(rows.max(2), cols, 0);
    // `capture-pane` joins rows with a bare LF, which staircases each row off
    // the previous one's end column unless it is promoted to CRLF first (the
    // same seeding fix the live channel applies).
    parser.process(&lf_to_crlf(strip_trailing_row_terminator(raw)));

    let screen = parser.screen();
    (0..rows)
        .map(|row| {
            let last = row_last_col(screen, row, cols);
            let mut out = row_to_ansi_upto(screen, row, last);
            if last < cols {
                // Reset before padding so a styled final cell (a background
                // fill) does not bleed its colour across the gap.
                out.push_str("\x1b[0m");
                out.extend(std::iter::repeat_n(' ', (cols - last) as usize));
            }
            out
        })
        .collect()
}

/// Assemble the last `max_lines` rows of (scrollback + visible screen) as
/// per-row ANSI, and return that plus the full scrollback depth. vt100 only
/// formats the *visible* window, so we read it at successive scrollback offsets
/// (steps of one screen height) and stitch by absolute row index, then restore
/// the live-edge offset. Mirrors `capture-pane -S -<lines>`: history lines
/// first, the live screen as the last `rows` lines, `history` = total
/// scrollback.
fn grid_content(
    parser: &mut vt100::Parser,
    max_lines: usize,
    cols: u16,
    rows: u16,
) -> (String, usize) {
    let h = (rows as usize).max(1);
    let saved = parser.screen().scrollback();
    // Clamp to the maximum to discover how much scrollback actually exists.
    parser.screen_mut().set_scrollback(usize::MAX >> 4);
    let total_sb = parser.screen().scrollback();
    let total = total_sb + h;
    let want = max_lines.clamp(h.min(total), total);
    let target_low = total - want;

    // Stream rows directly in ascending order (`target_low..total`) into a
    // single pre-sized buffer without allocating per-row `Option<String>`s.
    let mut content = String::with_capacity(want.saturating_mul(usize::from(cols).max(16) + 8));
    let mut next_g = target_low;
    while next_g < total {
        let sb = total_sb.saturating_sub(next_g);
        parser.screen_mut().set_scrollback(sb);
        let base = total_sb - sb;
        let screen = parser.screen();
        let start_r = next_g.saturating_sub(base);
        for r in start_r..h {
            let g = base + r;
            if g >= total {
                break;
            }
            let last = row_last_col(screen, r as u16, cols);
            write_row_to_ansi_upto(&mut content, screen, r as u16, last);
            // Reset between rows so no SGR state bleeds across the newline.
            content.push_str("\x1b[0m\n");
            next_g = g + 1;
        }
    }
    parser.screen_mut().set_scrollback(saved);
    (content, total_sb)
}

/// Shared state the reader thread owns for a channel's lifetime. A named
/// struct (rather than closure captures) so the reader loop is a plain
/// function tests can drive against a raw socket without arming a real
/// `pipe-pane`.
struct ReaderCtx {
    parser: Arc<Mutex<vt100::Parser>>,
    stop: Arc<AtomicBool>,
    seeded: Arc<AtomicBool>,
    stream: Arc<Mutex<Option<UnixStream>>>,
    app_cursor: Arc<AtomicBool>,
    alive: Arc<AtomicBool>,
    wakeup: Arc<Mutex<Option<ChangeWakeup>>>,
    /// Latest decoded OSC 52 clipboard write from the pane, awaiting a
    /// consumer (see [`VtChannel::take_clipboard`]). Single-slot: a newer
    /// copy overwrites an unconsumed older one, matching clipboard
    /// semantics (only the last copy matters).
    clipboard: Arc<Mutex<Option<String>>>,
    /// Chunk-arrival bookkeeping for the sample debounce (see the fields of the
    /// same name on `VtChannel`): a chunk counter, the last chunk's arrival
    /// (millis since `CHUNK_CLOCK`), and the gap between the two most recent
    /// chunks.
    chunk_seq: Arc<AtomicU64>,
    last_chunk_ms: Arc<AtomicU64>,
    prev_gap_ms: Arc<AtomicU64>,
    /// `true` while the pane has opened, but not yet closed, DEC synchronized
    /// update mode (`CSI ? 2026 h` / `CSI ? 2026 l`). The parser intentionally
    /// keeps consuming those bytes, but samplers hold the last complete frame
    /// until the closing marker lands so a clear-then-repaint never escapes as
    /// a visible intermediate frame.
    sync_update_active: Arc<AtomicBool>,
    /// Grid generation, bumped after every parsed chunk so `sample`'s
    /// assembly cache invalidates the moment the grid could differ. Distinct
    /// from `chunk_seq`: re-seeds bump this too, and the debounce's
    /// first-chunk special case must not see seed bumps.
    grid_gen: Arc<AtomicU64>,
    /// Bumped under `parser.lock()` whenever a seed replaces the parser, so
    /// `run_reader` resets its streaming sequence normalizer on the next chunk.
    seed_epoch: Arc<AtomicU64>,
}

#[cfg(test)]
use crate::mux::vt_backend::cbt_target_col;
use crate::mux::vt_backend::VtSequenceNormalizer;

/// Result of scanning one raw `pipe-pane` read for synchronized-update
/// boundaries. The scanner observes bytes only; the same bytes still go
/// straight into `vt100::Parser`, so the ordinary output path adds no copies,
/// buffering, or allocations.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct SyncUpdateScan {
    was_active: bool,
    is_active: bool,
    completed_frame: bool,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
enum SyncScanState {
    #[default]
    Idle,
    Esc,
    Csi,
    DecPrivate,
}

/// Streaming recognizer for DEC private mode 2026 (`CSI ? ... 2026 ... h/l`),
/// including multi-parameter forms such as `CSI ? 25 ; 2026 l` split across
/// arbitrary read boundaries.
#[derive(Debug, Default)]
struct SyncUpdateScanner {
    state: SyncScanState,
    current_param: u32,
    has_digits: bool,
    saw_2026: bool,
    active: bool,
}

impl SyncUpdateScanner {
    fn feed(&mut self, bytes: &[u8]) -> SyncUpdateScan {
        let was_active = self.active;
        if self.state == SyncScanState::Idle && !bytes.contains(&0x1b) {
            return SyncUpdateScan {
                was_active,
                is_active: self.active,
                completed_frame: false,
            };
        }
        let mut completed_frame = false;

        for &byte in bytes {
            match self.state {
                SyncScanState::Idle => {
                    if byte == 0x1b {
                        self.state = SyncScanState::Esc;
                    }
                }
                SyncScanState::Esc => {
                    self.state = match byte {
                        b'[' => SyncScanState::Csi,
                        0x1b => SyncScanState::Esc,
                        _ => SyncScanState::Idle,
                    };
                }
                SyncScanState::Csi => match byte {
                    b'?' => {
                        self.current_param = 0;
                        self.has_digits = false;
                        self.saw_2026 = false;
                        self.state = SyncScanState::DecPrivate;
                    }
                    0x1b => self.state = SyncScanState::Esc,
                    _ => self.state = SyncScanState::Idle,
                },
                SyncScanState::DecPrivate => match byte {
                    b'0'..=b'9' => {
                        self.current_param = self
                            .current_param
                            .saturating_mul(10)
                            .saturating_add(u32::from(byte - b'0'));
                        self.has_digits = true;
                    }
                    b';' => {
                        if self.has_digits && self.current_param == 2026 {
                            self.saw_2026 = true;
                        }
                        self.current_param = 0;
                        self.has_digits = false;
                    }
                    b'h' => {
                        if self.saw_2026 || (self.has_digits && self.current_param == 2026) {
                            self.active = true;
                        }
                        self.state = SyncScanState::Idle;
                    }
                    b'l' => {
                        if self.saw_2026 || (self.has_digits && self.current_param == 2026) {
                            completed_frame |= self.active;
                            self.active = false;
                        }
                        self.state = SyncScanState::Idle;
                    }
                    0x1b => self.state = SyncScanState::Esc,
                    _ => self.state = SyncScanState::Idle,
                },
            }
        }

        SyncUpdateScan {
            was_active,
            is_active: self.active,
            completed_frame,
        }
    }

    /// Fail open after the socket's existing read timeout. A malformed app
    /// that emits begin without end must not freeze its preview forever.
    fn force_end(&mut self) -> bool {
        let was_active = self.active;
        self.active = false;
        self.state = SyncScanState::Idle;
        self.current_param = 0;
        self.has_digits = false;
        self.saw_2026 = false;
        was_active
    }
}

/// The channel's reader loop: accept the forwarder's connection, publish the
/// writable half for input dispatch, then pump pane output into the vt100
/// grid, waking viewers on every change. Runs on its own thread; exits on
/// pipe EOF, socket error, or `stop`.
fn run_reader(listener: UnixListener, ctx: ReaderCtx) {
    let Ok((conn, _)) = listener.accept() else {
        return;
    };
    // Publish the writable half so input dispatch can reach the pane.
    if let Ok(w) = conn.try_clone() {
        *ctx.stream.lock().unwrap_or_else(|p| p.into_inner()) = Some(w);
    }
    // The forwarder is connected: the channel is now the live
    // single-writer. `acquire` is blocked until this flips.
    ctx.alive.store(true, Ordering::Relaxed);
    let mut conn = conn;
    let _ = conn.set_read_timeout(Some(Duration::from_millis(200)));
    let mut buf = [0u8; 8192];
    let mut osc52 = Osc52Scanner::new();
    let mut sync_updates = SyncUpdateScanner::default();
    let mut normalizer = VtSequenceNormalizer::default();
    let mut seen_seed_epoch = ctx.seed_epoch.load(Ordering::Relaxed);
    while !ctx.stop.load(Ordering::Relaxed) {
        match conn.read(&mut buf) {
            Ok(0) => break,
            Ok(n) => {
                // The vt100 parser below silently drops OSC 52, and in
                // live-send no tmux client is attached for `set-clipboard`
                // to forward to, so this tap is the ONLY path an agent's
                // copy has to the host clipboard (#2420). It is independent
                // of grid state, so it runs on every chunk, including the
                // pre-seed ones dropped just below: a copy that lands while
                // the channel is arming has no other route to the host.
                let copied = osc52.feed(&buf[..n]);
                if let Some(text) = copied.as_ref() {
                    if let Ok(mut guard) = ctx.clipboard.lock() {
                        *guard = Some(text.clone());
                    }
                }
                // Keep synchronized-update tracking aligned across the pre-seed
                // boundary too (#3771): dropping a pre-seed opener or closer
                // before the scanner sees it would invert the gate on the first
                // live frame.
                let sync = sync_updates.feed(&buf[..n]);
                // Bytes that arrive before the seed are ALREADY IN IT, so they
                // must be dropped rather than applied. `arm` orders the pipe
                // first and the seed second (pipe-pane, wait for the forwarder
                // to connect, then `capture-pane`), so tmux has folded every
                // byte written during that window into the grid the seed is
                // taken from. The old code held these bytes and replayed them
                // once `seeded` flipped, which applied them TWICE: the pane's
                // output appeared duplicated a screenful lower, with zsh's
                // PROMPT_EOL_MARK duplicated onto a row tmux has none on, and
                // every later row shifted down by the length of the double.
                // An alternate-screen agent repaints in full and washed that
                // out within a frame, but a shell pane only ever appends, so
                // it stayed on screen until the next reseed.
                //
                // Dropping is the right side to err on: the seed carries an
                // absolute CUP, so later output still lands on the correct cell
                // and merely overwrites, whereas a duplicate displaces every
                // row after it and compounds on each re-arm.
                //
                // Be clear about what this costs. Bytes tmux emitted after the
                // capture body was taken but before `seeded` flips are in
                // neither the seed nor the grid, so they are LOST, not merely
                // reordered, and they used to be applied correctly. The window
                // is the seed's own application time, measured at 4-5ms to take
                // the capture plus 4-5ms to parse it into a fresh 2000-line
                // grid, so it is milliseconds and not sub-millisecond.
                // `reconcile_grid` heals it, but only once the pane goes quiet
                // for two passes, since the drift check deliberately stands
                // down while output is still arriving. A pane that streams
                // without pause therefore carries the gap until it settles.
                // Taking the seed BEFORE arming the pipe would make every
                // observed byte post-capture and remove this path entirely; it
                // is the better shape and is left as follow-up rather than
                // folded into a bug fix.
                if !ctx.seeded.load(Ordering::Relaxed) {
                    // A pre-seed copy still needs a wakeup to be drained; the
                    // grid-change wakeup below is not reached on this path. Only
                    // wake when there was actually something to publish, so a
                    // dropped chunk carrying no copy stays silent.
                    if copied.is_some() {
                        notify_change_wakeup(&ctx.wakeup);
                    }
                    continue;
                }

                // A frame that remains open after this read must become
                // unpublished BEFORE the parser can expose its first partial
                // cells. Conversely, a closing read stays unpublished until
                // all of its bytes have been parsed and `grid_gen` has been
                // bumped under the same parser lock (#3636, #3770).
                if sync.is_active {
                    ctx.sync_update_active.store(true, Ordering::Release);
                }
                if let Ok(mut p) = ctx.parser.lock() {
                    let epoch = ctx.seed_epoch.load(Ordering::Relaxed);
                    if epoch != seen_seed_epoch {
                        normalizer.reset();
                        seen_seed_epoch = epoch;
                    }
                    normalizer.process_with_scrollback(&mut p, Some(SCROLLBACK_LINES), &buf[..n]);
                    ctx.app_cursor
                        .store(p.screen().application_cursor(), Ordering::Relaxed);
                    // Bump `grid_gen` while still holding the parser lock so a
                    // concurrent guarded reseed cannot observe a stale
                    // generation and discard this chunk (#3636).
                    ctx.grid_gen.fetch_add(1, Ordering::Relaxed);
                    if !sync.is_active {
                        ctx.sync_update_active.store(false, Ordering::Release);
                    }
                } else if !sync.is_active {
                    ctx.sync_update_active.store(false, Ordering::Release);
                }
                // Stamp this chunk's arrival so the capture worker can tell a
                // lone chunk (keystroke echo) from a back-to-back stream (a
                // multi-chunk repaint) and hold the sample until the stream
                // settles. Publish `last_chunk_ms` and `prev_gap_ms` BEFORE
                // Release-storing `chunk_seq` so Acquire readers never see
                // `chunk_seq > 0` paired with an uninitialized `last_chunk_ms`.
                let prev_seq = ctx.chunk_seq.load(Ordering::Relaxed);
                let now = chunk_now_ms();
                let prev = ctx.last_chunk_ms.swap(now, Ordering::Relaxed);
                ctx.prev_gap_ms.store(
                    if sync.completed_frame && !sync.is_active {
                        // The completed synchronized frame is already stable;
                        // classify it like a lone echo so the older heuristic
                        // debounce cannot add 6ms after the authoritative end
                        // marker. The inter-publish floor still paces genuinely
                        // sustained output.
                        u64::MAX
                    } else if prev_seq == 0 {
                        u64::MAX
                    } else {
                        now.saturating_sub(prev)
                    },
                    Ordering::Relaxed,
                );
                ctx.chunk_seq.store(prev_seq + 1, Ordering::Release);
                // Wake only for a publishable grid. Intermediate chunks inside
                // a synchronized frame deliberately stay quiet; the closing
                // chunk wakes once with the completed frame. Ordinary output
                // remains exactly as immediate as before.
                if !sync.is_active {
                    notify_change_wakeup(&ctx.wakeup);
                }
            }
            Err(ref e)
                if e.kind() == std::io::ErrorKind::WouldBlock
                    || e.kind() == std::io::ErrorKind::TimedOut =>
            {
                // A well-formed synchronized repaint closes within its output
                // burst and never reaches this branch. For an unterminated
                // frame, the existing 200ms socket timeout is a zero-overhead
                // fail-open timer: publish the latest cells rather than leave
                // the pane permanently frozen.
                if sync_updates.force_end() {
                    ctx.sync_update_active.store(false, Ordering::Release);
                    ctx.prev_gap_ms.store(u64::MAX, Ordering::Relaxed);
                    notify_change_wakeup(&ctx.wakeup);
                }
            }
            Err(_) => break,
        }
    }
    sync_updates.force_end();
    ctx.sync_update_active.store(false, Ordering::Release);
    // Reader is exiting (pipe EOF / socket error / stop): the
    // forwarder is gone, so the channel is no longer the live
    // single-writer. Input dispatch and capture both fall back.
    ctx.alive.store(false, Ordering::Relaxed);
    // Wake parked viewers so they observe the death promptly
    // instead of waiting out their heartbeat sleep.
    notify_change_wakeup(&ctx.wakeup);
}

/// Transport backing a [`VtChannel`]: either a zero-overhead native mux preview
/// stream or a legacy `tmux pipe-pane -IO` reader + local `vt100::Parser`.
enum VtTransport {
    Native(crate::mux::client::MuxPreviewStream),
    Tmux(Box<TmuxVtState>),
}

struct TmuxVtState {
    /// `=name:^.0`, the exact pane target for tmux commands.
    target: String,
    parser: Arc<Mutex<vt100::Parser>>,
    /// Writable half of the socket, `Some` once the forwarder connects. Shared
    /// with the reader thread, which fills it after `accept`.
    stream: Arc<Mutex<Option<UnixStream>>>,
    /// DECCKM snapshot, refreshed by the reader thread on each grid change.
    app_cursor: Arc<AtomicBool>,
    /// `true` while the forwarder is connected and the reader loop is running.
    alive: Arc<AtomicBool>,
    /// Slot for one in-process poller's wakeup (the TUI capture worker).
    wakeup: Arc<Mutex<Option<ChangeWakeup>>>,
    /// Latest decoded OSC 52 clipboard write from the pane.
    clipboard: Arc<Mutex<Option<String>>>,
    /// Number of chunks the reader has parsed.
    chunk_seq: Arc<AtomicU64>,
    /// Arrival of the most recent chunk (millis since `CHUNK_CLOCK`).
    last_chunk_ms: Arc<AtomicU64>,
    /// Interval between the two most recent chunks (millis).
    prev_gap_ms: Arc<AtomicU64>,
    /// Publication gate for DEC synchronized updates.
    sync_update_active: Arc<AtomicBool>,
    /// Grid generation (cache key half of `sample_cache`).
    grid_gen: Arc<AtomicU64>,
    /// Bumped under `parser.lock()` whenever a seed replaces the parser.
    seed_epoch: Arc<AtomicU64>,
    /// Owner-only (0700) directory holding `sock_path`; removed on drop.
    sock_dir: PathBuf,
    sock_path: PathBuf,
    stop: Arc<AtomicBool>,
    reader: Mutex<Option<std::thread::JoinHandle<()>>>,
    cols: AtomicU16,
    rows: AtomicU16,
    last_size_check: Mutex<Instant>,
    /// Grid generation a cursor drift was first seen at, or `None` when in sync.
    pending_drift: Mutex<Option<u64>>,
    /// When this process last refreshed the cross-process VT-owner heartbeat.
    last_owner_hb: Mutex<Instant>,
}

/// One shared pane channel: a vt100 grid fed by either the native mux daemon
/// or a `tmux pipe-pane -IO` byte stream, plus keystroke injection. Methods
/// take `&self` (interior mutability) so many viewers share one `Arc`.
pub struct VtChannel {
    /// Session name; the registry key.
    name: String,
    /// The last assembled sample, keyed by (generation, window, size).
    sample_cache: Mutex<Option<SampleCache>>,
    transport: VtTransport,
}

/// One cached [`VtChannel::sample`] assembly, valid while the grid
/// generation, requested window, and grid size all match.
struct SampleCache {
    grid_gen: u64,
    max_lines: usize,
    cols: u16,
    rows: u16,
    content: String,
    cursor: PaneCursor,
}

impl VtChannel {
    /// Get the shared channel for `session`, arming a new one if none is live.
    /// Returns `None` if tmux is too old or the pane is gone or any tmux/socket
    /// step fails; callers then use the legacy capture/send-keys path. The
    /// returned `Arc` keeps the channel alive; drop it to release this viewer's
    /// hold (the channel tears down when the last `Arc` drops).
    pub fn acquire(session: &str) -> Option<Arc<VtChannel>> {
        // Only a LIVE registry entry is reusable. A dead one (its pane was
        // killed and the tmux session recreated under the same name, e.g. a
        // session restart) must not be handed out: a viewer that received it
        // would sit on the capture fallback forever, and by holding the Arc
        // it would keep the corpse registered for the next viewer to trip
        // over. Arming fresh replaces the registry entry; the dead channel's
        // Drop leaves the replacement alone (its own weak no longer
        // upgrades).
        if let Some(ch) = lookup(session).filter(|c| c.is_alive()) {
            return Some(ch);
        }
        // Serialize arming per session: take (or create) this session's arm
        // lock, then re-check the registry under it, so the loser of a
        // concurrent race adopts the winner's channel instead of arming a
        // second pipe over it. The REGISTRY lock stays out of this: it is
        // taken on every keystroke and must never wait out an arm (~500ms).
        let arm_lock = ARM_LOCKS
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .entry(session.to_string())
            .or_default()
            .clone();
        let result = {
            let _armed = arm_lock.lock().unwrap_or_else(|p| p.into_inner());
            if let Some(ch) = lookup(session).filter(|c| c.is_alive()) {
                Some(ch)
            } else {
                // No `?` here: an arm failure must still fall through to the
                // prune below, or failed sessions would pile up in ARM_LOCKS.
                Self::arm(session).map(|ch| {
                    let ch = Arc::new(ch);
                    // With arms serialized, no live competitor can exist
                    // here; insert replaces at most a dead entry (whose Drop
                    // leaves the replacement alone, since its own weak no
                    // longer upgrades).
                    REGISTRY
                        .lock()
                        .unwrap_or_else(|p| p.into_inner())
                        .insert(session.to_string(), Arc::downgrade(&ch));
                    ch
                })
            }
        };
        // Drop finished arm locks so the map tracks in-flight arms only. Our
        // own entry survives while another acquire holds a clone (count > 1
        // besides the map's).
        ARM_LOCKS
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .retain(|_, l| Arc::strong_count(l) > 1);
        result
    }

    #[cfg(test)]
    fn tmux_state(&self) -> &TmuxVtState {
        match &self.transport {
            VtTransport::Tmux(state) => state,
            VtTransport::Native(_) => panic!("expected Tmux transport in test"),
        }
    }

    fn application_cursor(&self) -> bool {
        match &self.transport {
            VtTransport::Native(native) => native.application_cursor(),
            VtTransport::Tmux(tmux) => tmux.app_cursor.load(Ordering::Relaxed),
        }
    }

    fn arm(name: &str) -> Option<Self> {
        if crate::mux::is_native() {
            // Pass cols=0, rows=0 so the daemon preserves the pane's current
            // geometry and returns it authoritatively in the initial Snapshot
            // (avoiding a throwaway `metadata()` socket connection).
            let stream = crate::mux::client::MuxPreviewStream::connect_with_options(
                &crate::mux::socket_path(),
                name,
                0,
                0,
                crate::mux::configured_scrollback_lines(),
                crate::mux::active_vt_engine(),
                false,
            )
            .ok()?;
            let (cols, rows) = stream.size();
            tracing::info!(
                session = %name,
                cols,
                rows,
                pid = std::process::id(),
                "vt channel armed (native mux preview stream)"
            );
            return Some(Self {
                name: name.to_string(),
                sample_cache: Mutex::new(None),
                transport: VtTransport::Native(stream),
            });
        }

        if !tmux_supports_pipe_pane_io() {
            return None;
        }
        let target = crate::tmux::utils::exact_pane_target(name)?;
        // `pipe-pane` is exclusive per pane: arming replaces (and thereby
        // kills) any other process's forwarder. Two aoe processes viewing the
        // same pane (a second TUI, the serve daemon's web live view) used to
        // fight over it on their re-arm throttles, flipping each other back
        // to the capture fallback every few seconds. Claim the cross-process
        // VT-owner lock BEFORE probing geometry so contended retries avoid an
        // unnecessary `display-message` fork; a missing session exits quietly
        // without logging false contention.
        let session = crate::tmux::Session::from_name(name);
        if !session.exists() {
            return None;
        }
        let owner = vt_owner_id();
        if !session.claim_vt_owner(&owner, crate::tmux::session::VT_OWNER_TTL) {
            match record_vt_contention_log(&target) {
                ContentionLogDecision::FirstInfo => {
                    tracing::info!(
                        %target,
                        pid = std::process::id(),
                        "vt: pipe owned by another process; using capture fallback"
                    );
                }
                ContentionLogDecision::PeriodicDebug => {
                    tracing::debug!(
                        %target,
                        pid = std::process::id(),
                        "vt: pipe still owned by another process; staying on capture fallback"
                    );
                }
                ContentionLogDecision::Suppress => {}
            }
            return None;
        }
        // Arming only needs the geometry; the cursor rides along because the
        // probe is shared with `reconcile_grid` and costs one fork either way.
        // Release the owner lock on any setup failure so another process never
        // has to wait out `VT_OWNER_TTL`, and resolve `current_exe` + bind the
        // socket before spawning `run_reader` so no thread or temp dir can leak.
        let Some((cols, rows, _, _)) = pane_size_cursor(&target) else {
            session.release_vt_owner(&owner);
            return None;
        };
        let Ok(exe) = std::env::current_exe() else {
            session.release_vt_owner(&owner);
            return None;
        };
        // Guard against vt100 0.16's 1-row wrap underflow panic (`rows.max(2)`).
        let parser = Arc::new(Mutex::new(vt100::Parser::new(
            rows.max(2),
            cols.max(1),
            SCROLLBACK_LINES,
        )));
        let stop = Arc::new(AtomicBool::new(false));
        let seeded = Arc::new(AtomicBool::new(false));
        let stream: Arc<Mutex<Option<UnixStream>>> = Arc::new(Mutex::new(None));
        let app_cursor = Arc::new(AtomicBool::new(false));
        let alive = Arc::new(AtomicBool::new(false));
        let clipboard: Arc<Mutex<Option<String>>> = Arc::new(Mutex::new(None));
        // Bind the socket inside an owner-only (0700) directory so other users
        // on a shared host cannot connect to the pane channel and capture
        // keystrokes or spoof rendered output (mirrors the worker-dir
        // convention in `src/process/worker.rs`). On macOS/BSD the socket
        // file's own mode is ignored by `connect`, so the 0700 parent is the
        // real gate; the short per-channel path also stays well under the
        // macOS `sun_path` limit.
        let n = SOCK_COUNTER.fetch_add(1, Ordering::Relaxed);
        let sock_dir = std::env::temp_dir().join(format!("aoe-vt-{}-{n}", std::process::id()));
        let setup_socket = || -> Option<(PathBuf, UnixListener)> {
            let _ = std::fs::remove_dir_all(&sock_dir);
            std::fs::create_dir_all(&sock_dir).ok()?;
            {
                use std::os::unix::fs::PermissionsExt;
                std::fs::set_permissions(&sock_dir, std::fs::Permissions::from_mode(0o700)).ok()?;
            }
            let sock_path = sock_dir.join("s.sock");
            Some((sock_path.clone(), UnixListener::bind(&sock_path).ok()?))
        };
        let Some((sock_path, listener)) = setup_socket() else {
            let _ = std::fs::remove_dir_all(&sock_dir);
            session.release_vt_owner(&owner);
            return None;
        };

        let wakeup: Arc<Mutex<Option<ChangeWakeup>>> = Arc::new(Mutex::new(None));
        let chunk_seq = Arc::new(AtomicU64::new(0));
        let last_chunk_ms = Arc::new(AtomicU64::new(0));
        let prev_gap_ms = Arc::new(AtomicU64::new(u64::MAX));
        let sync_update_active = Arc::new(AtomicBool::new(false));
        let grid_gen = Arc::new(AtomicU64::new(0));
        let seed_epoch = Arc::new(AtomicU64::new(0));
        let reader = {
            let ctx = ReaderCtx {
                parser: parser.clone(),
                stop: stop.clone(),
                seeded: seeded.clone(),
                stream: stream.clone(),
                app_cursor: app_cursor.clone(),
                alive: alive.clone(),
                wakeup: wakeup.clone(),
                clipboard: clipboard.clone(),
                chunk_seq: chunk_seq.clone(),
                last_chunk_ms: last_chunk_ms.clone(),
                prev_gap_ms: prev_gap_ms.clone(),
                sync_update_active: sync_update_active.clone(),
                grid_gen: grid_gen.clone(),
                seed_epoch: seed_epoch.clone(),
            };
            std::thread::spawn(move || run_reader(listener, ctx))
        };

        let pipe_cmd = format!(
            "{} __vt-pipe {}",
            sh_quote(&exe.to_string_lossy()),
            sh_quote(&sock_path.to_string_lossy())
        );
        let armed = crate::tmux::tmux_command()
            .args(["pipe-pane", "-IO", "-t", &target, &pipe_cmd])
            .output()
            .ok();
        if !armed.map(|o| o.status.success()).unwrap_or(false) {
            tracing::warn!(%target, "vt: tmux pipe-pane failed; falling back to capture");
            stop.store(true, Ordering::Relaxed);
            let _ = UnixStream::connect(&sock_path);
            let _ = reader.join();
            let _ = std::fs::remove_dir_all(&sock_dir);
            // Free the owner lock we claimed above so another process can arm
            // right away instead of waiting out the TTL on our failed attempt.
            session.release_vt_owner(&owner);
            return None;
        }

        // Wait for the forwarder to actually connect before publishing the
        // channel. `input_mode` treats a live channel as the single-writer and
        // sends ALL pane input through the socket; if we returned during this
        // startup gap, early keystrokes would hit a not-yet-connected socket
        // and be dropped instead of falling back to `send-keys`. If the
        // forwarder never connects, tear down and fall back to capture.
        let connect_deadline = Instant::now() + Duration::from_millis(500);
        while !alive.load(Ordering::Relaxed) {
            if Instant::now() >= connect_deadline {
                tracing::warn!(%target, "vt: forwarder did not connect; falling back to capture");
                stop.store(true, Ordering::Relaxed);
                let _ = crate::tmux::tmux_command()
                    .args(["pipe-pane", "-t", &target])
                    .output();
                let _ = UnixStream::connect(&sock_path);
                let _ = reader.join();
                let _ = std::fs::remove_dir_all(&sock_dir);
                session.release_vt_owner(&owner);
                return None;
            }
            std::thread::sleep(Duration::from_millis(2));
        }

        // Seed the current screen so an already-running agent shows up
        // immediately instead of starting blank (pipe-pane has no backlog).
        seed_parser(
            &target,
            &parser,
            &app_cursor,
            &grid_gen,
            &seed_epoch,
            cols,
            rows,
        );
        seeded.store(true, Ordering::Relaxed);
        clear_vt_contention_log(&target);
        tracing::info!(
            %target,
            cols,
            rows,
            pid = std::process::id(),
            "vt channel armed (pipe-pane -IO <-> vt100 grid)"
        );

        Some(Self {
            name: name.to_string(),
            sample_cache: Mutex::new(None),
            transport: VtTransport::Tmux(Box::new(TmuxVtState {
                target,
                parser,
                stream,
                app_cursor,
                alive,
                wakeup,
                clipboard,
                chunk_seq,
                last_chunk_ms,
                prev_gap_ms,
                sync_update_active,
                grid_gen,
                seed_epoch,
                sock_dir,
                sock_path,
                stop,
                reader: Mutex::new(Some(reader)),
                cols: AtomicU16::new(cols.max(1)),
                rows: AtomicU16::new(rows.max(1)),
                last_size_check: Mutex::new(Instant::now()),
                pending_drift: Mutex::new(None),
                last_owner_hb: Mutex::new(Instant::now()),
            })),
        })
    }

    /// Keep the cross-process VT-owner heartbeat fresh while this channel is
    /// held.
    fn refresh_owner_heartbeat(&self, tmux: &TmuxVtState) {
        let mut guard = tmux.last_owner_hb.lock().unwrap_or_else(|p| p.into_inner());
        if guard.elapsed() < Duration::from_millis(1500) {
            return;
        }
        *guard = Instant::now();
        drop(guard);
        let _ = crate::tmux::Session::from_name(&self.name).refresh_vt_owner(&vt_owner_id());
    }

    /// Reconcile the parser with the pane at most once a second (one
    /// `display-message` fork; rate-limited so it adds no periodic hitch).
    fn reconcile_grid(&self, tmux: &TmuxVtState) {
        if tmux.sync_update_active.load(Ordering::Acquire) {
            return;
        }
        let mut guard = tmux
            .last_size_check
            .lock()
            .unwrap_or_else(|p| p.into_inner());
        if guard.elapsed() < Duration::from_secs(1) {
            return;
        }
        *guard = Instant::now();
        drop(guard);
        let Some((c, r, cx, cy)) = pane_size_cursor(&tmux.target) else {
            return;
        };
        let (gc, gr) = (
            tmux.cols.load(Ordering::Relaxed),
            tmux.rows.load(Ordering::Relaxed),
        );
        let ((gcy, gcx), grid_gen) = match tmux.parser.lock() {
            Ok(p) => (
                p.screen().cursor_position(),
                tmux.grid_gen.load(Ordering::Relaxed),
            ),
            Err(_) => return,
        };
        let pending = tmux.pending_drift.lock().ok().and_then(|g| *g);
        match reconcile_step((c, r, cx, cy), (gc, gr, gcx, gcy), pending, grid_gen) {
            GridReconcile::InSync => Self::clear_drift(tmux),
            GridReconcile::ArmDrift => {
                if let Ok(mut g) = tmux.pending_drift.lock() {
                    *g = Some(grid_gen);
                }
            }
            GridReconcile::Resize => {
                tmux.cols.store(c.max(1), Ordering::Relaxed);
                tmux.rows.store(r.max(1), Ordering::Relaxed);
                Self::reseed(tmux, c.max(1), r.max(1), false);
            }
            GridReconcile::Reseed => {
                tracing::debug!(
                    target: "tmux.vt",
                    pane = %tmux.target,
                    tmux_cursor = ?(cx, cy),
                    grid_cursor = ?(gcx, gcy),
                    "vt: grid diverged from pane; reseeding",
                );
                Self::reseed(tmux, c.max(1), r.max(1), true);
            }
        }
    }

    /// Apply a resize just issued by `Session::resize_window` immediately so
    /// incoming agent SIGWINCH redraw bytes land on a correctly-sized `vt100`
    /// grid and `LiveCaptureWorker` wakes without waiting up to 1s for
    /// `reconcile_grid`'s periodic poll.
    pub(crate) fn apply_known_resize(&self, cols: u16, rows: u16) {
        match &self.transport {
            VtTransport::Native(_) => {
                // Native mode already sent the authoritative Resize RPC (with
                // its owner lease) on the control client; only clear any cached
                // sample so the next read reflects the daemon's Resized frame.
                if let Ok(mut cache) = self.sample_cache.lock() {
                    *cache = None;
                }
            }
            VtTransport::Tmux(tmux) => {
                if !tmux.alive.load(Ordering::Relaxed) || cols == 0 || rows == 0 {
                    return;
                }
                let prev_c = tmux.cols.swap(cols, Ordering::Relaxed);
                let prev_r = tmux.rows.swap(rows, Ordering::Relaxed);
                if prev_c == cols && prev_r == rows {
                    return;
                }
                if let Ok(mut guard) = tmux.last_size_check.lock() {
                    *guard = Instant::now();
                }
                if let Ok(mut cache) = self.sample_cache.lock() {
                    *cache = None;
                }
                if !Self::reseed(tmux, cols, rows, false) {
                    if let Ok(mut parser) = tmux.parser.lock() {
                        // Guard against vt100 0.16's 1-row wrap underflow panic.
                        parser.screen_mut().set_size(rows.max(2), cols.max(1));
                    }
                    tmux.grid_gen.fetch_add(1, Ordering::Relaxed);
                }
                notify_change_wakeup(&tmux.wakeup);
            }
        }
    }

    /// Forget any armed cursor drift.
    fn clear_drift(tmux: &TmuxVtState) {
        if let Ok(mut g) = tmux.pending_drift.lock() {
            *g = None;
        }
    }

    /// Rebuild the grid from `capture-pane` and clear any armed drift.
    fn reseed(tmux: &TmuxVtState, cols: u16, rows: u16, guarded: bool) -> bool {
        let since = guarded.then(|| tmux.grid_gen.load(Ordering::Relaxed));
        let pipe_probe = if guarded {
            tmux.stream
                .lock()
                .ok()
                .and_then(|g| g.as_ref().and_then(|s| s.try_clone().ok()))
        } else {
            None
        };
        let Some(stream) = capture_seed_stream(&tmux.target, rows) else {
            return false;
        };
        let seeded = swap_seeded_parser(
            &tmux.parser,
            &tmux.app_cursor,
            &tmux.grid_gen,
            &tmux.seed_epoch,
            since,
            pipe_probe.as_ref(),
            &stream,
            cols,
            rows,
        );
        if seeded {
            Self::clear_drift(tmux);
        }
        seeded
    }

    /// Rebuild the grid from a fresh `capture-pane` at its current size, so a
    /// grid that has stably diverged from tmux cannot stand indefinitely (#3612).
    pub(crate) fn resync_from_pane(&self) -> bool {
        let VtTransport::Tmux(tmux) = &self.transport else {
            return true;
        };
        if tmux.sync_update_active.load(Ordering::Acquire) {
            return false;
        }
        Self::reseed(
            tmux,
            tmux.cols.load(Ordering::Relaxed),
            tmux.rows.load(Ordering::Relaxed),
            true,
        )
    }

    /// Serialise up to `max_lines` of (scrollback + screen) to per-row ANSI,
    /// plus the authoritative cursor.
    pub fn sample(&self, max_lines: usize) -> Option<(String, Option<PaneCursor>)> {
        match &self.transport {
            VtTransport::Native(native) => {
                if native.synchronized_update_active() {
                    return None;
                }
                let (cols, rows) = native.size();
                let grid_gen = native.grid_gen();
                if let Ok(guard) = self.sample_cache.lock() {
                    if let Some(c) = guard.as_ref() {
                        if (c.grid_gen, c.max_lines, c.cols, c.rows)
                            == (grid_gen, max_lines, cols, rows)
                        {
                            return Some((c.content.clone(), Some(c.cursor)));
                        }
                    }
                }
                let (content, cols, rows, cursor) = native.with_vt(|vt| {
                    let modes = vt.modes();
                    if modes.synchronized_update {
                        return None;
                    }
                    let (c, r) = vt.size();
                    let (ansi, _total) = vt.render_ansi_rows(Some(max_lines));
                    let cur = crate::tmux::session::pane_cursor_from_mux(
                        vt.cursor(),
                        modes,
                        c,
                        r,
                        vt.history_size(),
                    );
                    Some((ansi, c, r, cur))
                })??;
                if let Ok(mut guard) = self.sample_cache.lock() {
                    *guard = Some(SampleCache {
                        grid_gen,
                        max_lines,
                        cols,
                        rows,
                        content: content.clone(),
                        cursor,
                    });
                }
                Some((content, Some(cursor)))
            }
            VtTransport::Tmux(tmux) => {
                if tmux.sync_update_active.load(Ordering::Acquire) {
                    return None;
                }
                self.reconcile_grid(tmux);
                self.refresh_owner_heartbeat(tmux);
                let cols = tmux.cols.load(Ordering::Relaxed);
                let rows = tmux.rows.load(Ordering::Relaxed);
                let grid_gen = tmux.grid_gen.load(Ordering::Relaxed);
                if let Ok(guard) = self.sample_cache.lock() {
                    if let Some(c) = guard.as_ref() {
                        if (c.grid_gen, c.max_lines, c.cols, c.rows)
                            == (grid_gen, max_lines, cols, rows)
                        {
                            return Some((c.content.clone(), Some(c.cursor)));
                        }
                    }
                }
                let mut p = tmux.parser.lock().ok()?;
                if tmux.sync_update_active.load(Ordering::Acquire) {
                    return None;
                }
                let (content, history) = grid_content(&mut p, max_lines, cols, rows);
                let mut cursor = cursor_from_screen(p.screen(), rows, cols);
                cursor.history_size = history as u32;
                drop(p);
                if let Ok(mut guard) = self.sample_cache.lock() {
                    *guard = Some(SampleCache {
                        grid_gen,
                        max_lines,
                        cols,
                        rows,
                        content: content.clone(),
                        cursor,
                    });
                }
                Some((content, Some(cursor)))
            }
        }
    }

    /// Sample the VISIBLE grid as `want_rows` rows padded to `want_cols`
    /// display columns, for splicing this pane into a composited window.
    pub(crate) fn sample_rows_padded(
        &self,
        want_cols: u16,
        want_rows: u16,
    ) -> Option<(Vec<String>, PaneCursor)> {
        match &self.transport {
            VtTransport::Native(native) => {
                if native.synchronized_update_active() {
                    return None;
                }
                let want_cols = want_cols.max(1);
                let want_rows = want_rows.max(1);
                let (ansi, cursor) = native.with_vt(|vt| {
                    let modes = vt.modes();
                    if modes.synchronized_update {
                        return None;
                    }
                    let (cols, rows) = vt.size();
                    let (ansi, _) = vt.render_ansi_rows(Some(rows.max(1) as usize));
                    let cursor = crate::tmux::session::pane_cursor_from_mux(
                        vt.cursor(),
                        modes,
                        cols,
                        rows,
                        0,
                    );
                    Some((ansi, cursor))
                })??;
                let out = capture_rows_padded(ansi.as_bytes(), want_cols, want_rows);
                Some((out, cursor))
            }
            VtTransport::Tmux(tmux) => {
                if tmux.sync_update_active.load(Ordering::Acquire) {
                    return None;
                }
                self.reconcile_grid(tmux);
                self.refresh_owner_heartbeat(tmux);
                let cols = tmux.cols.load(Ordering::Relaxed);
                let rows = tmux.rows.load(Ordering::Relaxed);
                let want_cols = want_cols.max(1);
                let want_rows = want_rows.max(1);

                let p = tmux.parser.lock().ok()?;
                if tmux.sync_update_active.load(Ordering::Acquire) {
                    return None;
                }
                let screen = p.screen();
                let readable_cols = cols.min(want_cols);
                let out = (0..want_rows)
                    .map(|row| {
                        if row >= rows {
                            return " ".repeat(want_cols as usize);
                        }
                        let last = row_last_col(screen, row, readable_cols);
                        let mut line = row_to_ansi_upto(screen, row, last);
                        if last < want_cols {
                            line.push_str("\x1b[0m");
                            line.extend(std::iter::repeat_n(' ', (want_cols - last) as usize));
                        }
                        line
                    })
                    .collect();
                let cursor = cursor_from_screen(screen, rows, cols);
                drop(p);
                Some((out, cursor))
            }
        }
    }

    /// Whether the forwarder is connected and the reader loop is running.
    pub fn is_alive(&self) -> bool {
        match &self.transport {
            VtTransport::Native(native) => native.is_alive(),
            VtTransport::Tmux(tmux) => tmux.alive.load(Ordering::Relaxed),
        }
    }

    /// Whether the pane is between DEC synchronized-update begin/end markers.
    pub(crate) fn synchronized_update_active(&self) -> bool {
        match &self.transport {
            VtTransport::Native(native) => native.synchronized_update_active(),
            VtTransport::Tmux(tmux) => tmux.sync_update_active.load(Ordering::Acquire),
        }
    }

    /// Take the newest OSC 52 clipboard write the pane has emitted since the
    /// last call, if any.
    pub fn take_clipboard(&self) -> Option<String> {
        match &self.transport {
            VtTransport::Native(native) => native.take_clipboard(),
            VtTransport::Tmux(tmux) => tmux
                .clipboard
                .lock()
                .ok()
                .and_then(|mut guard| guard.take()),
        }
    }

    /// Register the in-process poller wakeup this channel pokes on each grid
    /// change (and on death).
    pub(crate) fn set_change_wakeup(&self, wakeup: ChangeWakeup) {
        match &self.transport {
            VtTransport::Native(native) => native.set_change_wakeup(wakeup),
            VtTransport::Tmux(tmux) => {
                if let Ok(mut guard) = tmux.wakeup.lock() {
                    *guard = Some(wakeup);
                }
            }
        }
    }

    /// Chunk-arrival timing for the capture worker's repaint-quiescence
    /// debounce: `(since_last_chunk_ms, prev_gap_ms)`.
    pub(crate) fn chunk_timing(&self) -> Option<(u64, u64)> {
        match &self.transport {
            VtTransport::Native(native) => native.chunk_timing(),
            VtTransport::Tmux(tmux) => {
                if tmux.chunk_seq.load(Ordering::Acquire) == 0 {
                    return None;
                }
                let since_last =
                    chunk_now_ms().saturating_sub(tmux.last_chunk_ms.load(Ordering::Relaxed));
                Some((since_last, tmux.prev_gap_ms.load(Ordering::Relaxed)))
            }
        }
    }

    fn write_input(&self, bytes: &[u8]) -> bool {
        match &self.transport {
            VtTransport::Native(native) => native.send_input(bytes).is_ok(),
            VtTransport::Tmux(tmux) => {
                use std::io::Write;
                let mut guard = tmux.stream.lock().unwrap_or_else(|p| p.into_inner());
                match guard.as_mut() {
                    Some(stream) => stream.write_all(bytes).is_ok(),
                    None => false,
                }
            }
        }
    }
}

impl Drop for VtChannel {
    fn drop(&mut self) {
        // Remove our registry entry, but only if it still points at us (a
        // concurrent re-arm under the same name must not be clobbered): our
        // weak no longer upgrades once we're dropping.
        {
            let mut reg = REGISTRY.lock().unwrap_or_else(|p| p.into_inner());
            if reg.get(&self.name).is_some_and(|w| w.upgrade().is_none()) {
                reg.remove(&self.name);
            }
        }
        match &self.transport {
            VtTransport::Native(native) => {
                native.detach();
            }
            VtTransport::Tmux(tmux) => {
                tmux.stop.store(true, Ordering::Relaxed);
                let _ = crate::tmux::tmux_command()
                    .args(["pipe-pane", "-t", &tmux.target])
                    .output();
                // Unblock a reader still parked in accept().
                let _ = UnixStream::connect(&tmux.sock_path);
                if let Some(h) = tmux.reader.lock().unwrap_or_else(|p| p.into_inner()).take() {
                    let _ = h.join();
                }
                // Remove the whole per-channel 0700 dir (socket included).
                let _ = std::fs::remove_dir_all(&tmux.sock_dir);
                crate::tmux::Session::from_name(&self.name).release_vt_owner(&vt_owner_id());
            }
        }
    }
}

enum Osc52Transport {
    Native(crate::mux::client::MuxPreviewStream),
    Tmux(Box<TmuxOsc52State>),
}

struct TmuxOsc52State {
    target: String,
    clipboard: Arc<Mutex<Option<String>>>,
    clipboard_seq: Arc<AtomicU64>,
    alive: Arc<AtomicBool>,
    stop: Arc<AtomicBool>,
    reader: Mutex<Option<std::thread::JoinHandle<()>>>,
    sock_dir: PathBuf,
    sock_path: PathBuf,
    last_owner_hb: Mutex<Instant>,
}

/// A raw `pipe-pane` reader used when a shell preview renders through
/// `capture-pane`. It observes OSC 52 writes without constructing a terminal
/// grid, so prompt redraws cannot affect the displayed frame.
pub struct Osc52Channel {
    name: String,
    transport: Osc52Transport,
}

impl Osc52Channel {
    /// Arm a read-only observer. `pipe-pane` is exclusive, so this uses the
    /// same cross-process owner lease as a VT grid and only runs when the grid
    /// transport is disabled for the displayed terminal pane.
    pub fn acquire(name: &str) -> Option<Arc<Self>> {
        if let Some(channel) = lookup_osc52(name).filter(|channel| channel.is_alive()) {
            return Some(channel);
        }
        let arm_lock = OSC52_ARM_LOCKS
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .entry(name.to_string())
            .or_default()
            .clone();
        let result = {
            let _armed = arm_lock.lock().unwrap_or_else(|p| p.into_inner());
            if let Some(channel) = lookup_osc52(name).filter(|channel| channel.is_alive()) {
                Some(channel)
            } else {
                Self::arm(name).map(|channel| {
                    let channel = Arc::new(channel);
                    OSC52_REGISTRY
                        .lock()
                        .unwrap_or_else(|p| p.into_inner())
                        .insert(name.to_string(), Arc::downgrade(&channel));
                    channel
                })
            }
        };
        OSC52_ARM_LOCKS
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .retain(|_, lock| Arc::strong_count(lock) > 1);
        result
    }

    fn arm(name: &str) -> Option<Self> {
        if crate::mux::is_native() {
            // Grid-free clipboard-only attach (`want_snapshot: false`, zero
            // local VT parser overhead, zero throwaway `metadata()` socket).
            let stream = crate::mux::client::MuxPreviewStream::connect_clipboard_only(
                &crate::mux::socket_path(),
                name,
            )
            .ok()?;
            return Some(Self {
                name: name.to_string(),
                transport: Osc52Transport::Native(stream),
            });
        }

        if !tmux_supports_pipe_pane_io() {
            return None;
        }
        let target = crate::tmux::utils::exact_pane_target(name)?;
        let session = crate::tmux::Session::from_name(name);
        let owner = vt_owner_id();
        if !session.claim_vt_owner(&owner, crate::tmux::session::VT_OWNER_TTL) {
            return None;
        }

        let n = SOCK_COUNTER.fetch_add(1, Ordering::Relaxed);
        let sock_dir = std::env::temp_dir().join(format!("aoe-osc52-{}-{n}", std::process::id()));
        let setup = || -> Option<(PathBuf, UnixListener)> {
            std::fs::create_dir_all(&sock_dir).ok()?;
            {
                use std::os::unix::fs::PermissionsExt;
                std::fs::set_permissions(&sock_dir, std::fs::Permissions::from_mode(0o700)).ok()?;
            }
            let sock_path = sock_dir.join("s.sock");
            Some((sock_path.clone(), UnixListener::bind(sock_path).ok()?))
        };
        let Some((sock_path, listener)) = setup() else {
            let _ = std::fs::remove_dir_all(&sock_dir);
            session.release_vt_owner(&owner);
            return None;
        };
        let Some(exe) = std::env::current_exe().ok() else {
            let _ = std::fs::remove_dir_all(&sock_dir);
            session.release_vt_owner(&owner);
            return None;
        };

        let alive = Arc::new(AtomicBool::new(false));
        let stop = Arc::new(AtomicBool::new(false));
        let clipboard = Arc::new(Mutex::new(None));
        let clipboard_seq = Arc::new(AtomicU64::new(0));
        let reader = {
            let alive = alive.clone();
            let stop = stop.clone();
            let clipboard = clipboard.clone();
            let clipboard_seq = clipboard_seq.clone();
            std::thread::spawn(move || {
                run_osc52_reader(listener, stop, alive, clipboard, clipboard_seq)
            })
        };
        let pipe_cmd = format!(
            "{} __vt-pipe {}",
            sh_quote(&exe.to_string_lossy()),
            sh_quote(&sock_path.to_string_lossy())
        );
        let armed = crate::tmux::tmux_command()
            .args(["pipe-pane", "-O", "-t", &target, &pipe_cmd])
            .output()
            .ok();
        if !armed.map(|o| o.status.success()).unwrap_or(false) {
            stop.store(true, Ordering::Relaxed);
            let _ = UnixStream::connect(&sock_path);
            let _ = reader.join();
            let _ = std::fs::remove_dir_all(&sock_dir);
            session.release_vt_owner(&owner);
            return None;
        }
        let deadline = Instant::now() + Duration::from_millis(500);
        while !alive.load(Ordering::Relaxed) {
            if Instant::now() >= deadline {
                stop.store(true, Ordering::Relaxed);
                let _ = crate::tmux::tmux_command()
                    .args(["pipe-pane", "-t", &target])
                    .output();
                let _ = UnixStream::connect(&sock_path);
                let _ = reader.join();
                let _ = std::fs::remove_dir_all(&sock_dir);
                session.release_vt_owner(&owner);
                return None;
            }
            std::thread::sleep(Duration::from_millis(2));
        }
        Some(Self {
            name: name.to_string(),
            transport: Osc52Transport::Tmux(Box::new(TmuxOsc52State {
                target,
                clipboard,
                clipboard_seq,
                alive,
                stop,
                reader: Mutex::new(Some(reader)),
                sock_dir,
                sock_path,
                last_owner_hb: Mutex::new(Instant::now()),
            })),
        })
    }

    pub fn is_alive(&self) -> bool {
        match &self.transport {
            Osc52Transport::Native(native) => native.is_alive(),
            Osc52Transport::Tmux(tmux) => tmux.alive.load(Ordering::Relaxed),
        }
    }

    /// Start a new consumer at the current event sequence. This intentionally
    /// skips a value emitted before the consumer began observing, mirroring the
    /// old per-WebSocket watch receiver's `borrow_and_update` baseline.
    pub fn clipboard_sequence(&self) -> u64 {
        match &self.transport {
            Osc52Transport::Native(native) => native.clipboard_sequence(),
            Osc52Transport::Tmux(tmux) => tmux.clipboard_seq.load(Ordering::Acquire),
        }
    }

    /// Return the latest clipboard write after `seen`, advancing only this
    /// consumer's cursor. Unlike a destructive slot read, every WebSocket can
    /// mark an event seen while only its size owner forwards it.
    pub fn clipboard_after(&self, seen: &mut u64) -> Option<String> {
        match &self.transport {
            Osc52Transport::Native(native) => native.clipboard_after(seen),
            Osc52Transport::Tmux(tmux) => {
                osc52_clipboard_after(&tmux.clipboard, &tmux.clipboard_seq, seen)
            }
        }
    }

    /// Whether the owner-heartbeat interval has elapsed so async callers can
    /// avoid spawning a blocking task on every capture frame.
    #[cfg(feature = "serve")]
    pub(crate) fn needs_owner_heartbeat(&self) -> bool {
        let Osc52Transport::Tmux(tmux) = &self.transport else {
            return false;
        };
        tmux.last_owner_hb
            .lock()
            .is_ok_and(|last| last.elapsed() >= Duration::from_millis(1500))
    }

    /// Keep the exclusive pipe owner lease alive while the terminal snapshot
    /// worker still observes this pane.
    pub(crate) fn refresh_owner_heartbeat(&self) {
        let Osc52Transport::Tmux(tmux) = &self.transport else {
            return;
        };
        let Ok(mut last) = tmux.last_owner_hb.lock() else {
            return;
        };
        if last.elapsed() < Duration::from_millis(1500) {
            return;
        }
        *last = Instant::now();
        drop(last);
        let _ = crate::tmux::Session::from_name(&self.name).refresh_vt_owner(&vt_owner_id());
    }
}

fn osc52_clipboard_after(
    clipboard: &Mutex<Option<String>>,
    clipboard_seq: &AtomicU64,
    seen: &mut u64,
) -> Option<String> {
    let seq = clipboard_seq.load(Ordering::Acquire);
    if seq == *seen {
        return None;
    }
    let text = clipboard.lock().ok().and_then(|slot| slot.clone())?;
    *seen = seq;
    Some(text)
}

fn run_osc52_reader(
    listener: UnixListener,
    stop: Arc<AtomicBool>,
    alive: Arc<AtomicBool>,
    clipboard: Arc<Mutex<Option<String>>>,
    clipboard_seq: Arc<AtomicU64>,
) {
    let Ok((mut conn, _)) = listener.accept() else {
        return;
    };
    alive.store(true, Ordering::Relaxed);
    let _ = conn.set_read_timeout(Some(Duration::from_millis(200)));
    let mut scanner = Osc52Scanner::new();
    let mut buf = [0u8; 8192];
    while !stop.load(Ordering::Relaxed) {
        match conn.read(&mut buf) {
            Ok(0) => break,
            Ok(n) => {
                if let Some(text) = scanner.feed(&buf[..n]) {
                    if let Ok(mut slot) = clipboard.lock() {
                        *slot = Some(text);
                        clipboard_seq.fetch_add(1, Ordering::Release);
                    }
                }
            }
            Err(ref e)
                if e.kind() == std::io::ErrorKind::WouldBlock
                    || e.kind() == std::io::ErrorKind::TimedOut => {}
            Err(_) => break,
        }
    }
    alive.store(false, Ordering::Relaxed);
}

impl Drop for Osc52Channel {
    fn drop(&mut self) {
        {
            let mut registry = OSC52_REGISTRY.lock().unwrap_or_else(|p| p.into_inner());
            if registry
                .get(&self.name)
                .is_some_and(|channel| channel.upgrade().is_none())
            {
                registry.remove(&self.name);
            }
        }
        match &self.transport {
            Osc52Transport::Native(native) => {
                native.detach();
            }
            Osc52Transport::Tmux(tmux) => {
                tmux.stop.store(true, Ordering::Relaxed);
                let _ = crate::tmux::tmux_command()
                    .args(["pipe-pane", "-t", &tmux.target])
                    .output();
                let _ = UnixStream::connect(&tmux.sock_path);
                if let Some(reader) = tmux.reader.lock().unwrap_or_else(|p| p.into_inner()).take() {
                    let _ = reader.join();
                }
                let _ = std::fs::remove_dir_all(&tmux.sock_dir);
                crate::tmux::Session::from_name(&self.name).release_vt_owner(&vt_owner_id());
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn contention_log_gate_deduplicates_within_cooldown_and_resets_on_clear() {
        let mut gate = ContentionLogGate::default();
        let t0 = Instant::now();
        assert_eq!(gate.record("s1:^.0", t0), ContentionLogDecision::FirstInfo);
        // Repeated 3-second retries stay silent within the cooldown window.
        assert_eq!(
            gate.record("s1:^.0", t0 + Duration::from_secs(3)),
            ContentionLogDecision::Suppress
        );
        assert_eq!(
            gate.record("s1:^.0", t0 + Duration::from_secs(60)),
            ContentionLogDecision::Suppress
        );
        // Independent target still gets its own first-transition info log.
        assert_eq!(
            gate.record("s2:^.0", t0 + Duration::from_secs(3)),
            ContentionLogDecision::FirstInfo
        );
        // After cooldown elapses, emit a single periodic debug reminder, then suppress again.
        let t_cool = t0 + VT_CONTENTION_LOG_COOLDOWN;
        assert_eq!(
            gate.record("s1:^.0", t_cool),
            ContentionLogDecision::PeriodicDebug
        );
        assert_eq!(
            gate.record("s1:^.0", t_cool + Duration::from_secs(3)),
            ContentionLogDecision::Suppress
        );
        // Clearing after a successful arm resets the target so a new contention logs at info.
        gate.clear("s1:^.0");
        assert_eq!(
            gate.record("s1:^.0", t_cool + Duration::from_secs(6)),
            ContentionLogDecision::FirstInfo
        );
    }

    #[test]
    fn contention_log_gate_bounds_entry_count() {
        let mut gate = ContentionLogGate::default();
        let t0 = Instant::now();
        for i in 0..(VT_CONTENTION_LOG_MAX_ENTRIES + 32) {
            let target = format!("sess-{i}:^.0");
            assert_eq!(
                gate.record(&target, t0 + Duration::from_millis(i as u64)),
                ContentionLogDecision::FirstInfo
            );
        }
        assert!(gate.entries.len() <= VT_CONTENTION_LOG_MAX_ENTRIES);
    }

    #[test]
    fn row_to_ansi_emits_exact_sgr_for_all_attributes_and_colors() {
        let mut p = vt100::Parser::new(2, 40, 0);
        // Default, standard 8-color fg/bg, bright 8-color, 256-color, truecolor RGB, and flags.
        p.process(
            b"A\x1b[1;3;31;44mBB\x1b[0;92;103mC\x1b[0;38;5;208;48;5;236mD\x1b[0;2;4;7;38;2;12;34;56;48;2;78;90;12mE",
        );
        let row = row_to_ansi(p.screen(), 0, 40);
        assert_eq!(
            row,
            concat!(
                "\x1b[0mA",
                "\x1b[0m\x1b[1;3;31;44mBB",
                "\x1b[0m\x1b[92;103mC",
                "\x1b[0m\x1b[38;5;208;48;5;236mD",
                "\x1b[0m\x1b[2;4;7;38;2;12;34;56;48;2;78;90;12mE",
            )
        );
    }

    #[test]
    fn synchronized_update_scanner_keeps_ordinary_output_immediate() {
        let mut scanner = SyncUpdateScanner::default();
        assert_eq!(
            scanner.feed(b"typed echo\r\n\x1b[31mred\x1b[0m"),
            SyncUpdateScan {
                was_active: false,
                is_active: false,
                completed_frame: false,
            }
        );
        assert!(!scanner.active);
    }

    #[test]
    fn synchronized_update_scanner_tracks_markers_split_across_reads() {
        let mut scanner = SyncUpdateScanner::default();

        let prefix = scanner.feed(b"\x1b[?20");
        assert!(!prefix.is_active, "partial begin marker is not active yet");

        let opened = scanner.feed(b"26h\x1b[2Jpartial repaint");
        assert!(!opened.was_active && opened.is_active);
        assert!(!opened.completed_frame);

        let partial_end = scanner.feed(b"\x1b[?202");
        assert!(partial_end.was_active && partial_end.is_active);
        assert!(!partial_end.completed_frame);

        let closed = scanner.feed(b"6l");
        assert!(closed.was_active && !closed.is_active);
        assert!(closed.completed_frame);
    }

    #[test]
    fn synchronized_update_completed_in_one_read_never_needs_a_gate() {
        let mut scanner = SyncUpdateScanner::default();
        let scan = scanner.feed(b"\x1b[?2026hcomplete repaint\x1b[?2026l");
        assert_eq!(
            scan,
            SyncUpdateScan {
                was_active: false,
                is_active: false,
                completed_frame: true,
            },
            "one parser call is already atomic and should publish immediately"
        );
    }

    #[test]
    fn synchronized_update_scanner_fails_open_and_rejects_near_matches() {
        let mut scanner = SyncUpdateScanner::default();
        assert!(!scanner.feed(b"\x1b[?2025hnot a marker").is_active);
        assert!(scanner.feed(b"\x1b[?2026hunfinished").is_active);
        assert!(scanner.force_end(), "unterminated frame must fail open");
        assert!(!scanner.active);
        assert!(!scanner.force_end(), "force_end is idempotent");
    }

    #[test]
    fn grid_content_preserves_interior_padding() {
        // A TUI lays a row out by positioning the cursor, not by writing runs of
        // spaces: "A" at col 0, then jump the cursor to col 11 (`ESC[12G`) and
        // write "B". The 10 cells in between are *default* (never written), so
        // vt100's `rows_formatted` skips them with `ESC[10C` (cursor forward).
        // `ansi_to_tui` ignores cursor movement, so the gap collapsed to "AB"
        // and aligned UIs lost their spacing (#2433). The literal serialiser
        // must emit those columns as real spaces.
        let mut p = vt100::Parser::new(2, 20, 0);
        p.process(b"A\x1b[12GB");
        let (content, _) = grid_content(&mut p, 2, 20, 2);
        assert!(
            content.contains("A          B"),
            "interior padding collapsed:\n{content:?}"
        );
        // No cursor-forward escape may leak into preview content.
        assert!(
            !content.contains("\x1b[10C") && !content.contains("\x1b[C"),
            "cursor-forward escape leaked:\n{content:?}"
        );
    }

    /// Display columns a row occupies once its escape sequences are removed.
    /// Measured as width, not `chars().count()`, so a wide glyph is counted as
    /// the two columns it actually paints.
    fn visible_width(row: &str) -> usize {
        use unicode_width::UnicodeWidthStr;
        UnicodeWidthStr::width(crate::tmux::utils::strip_ansi(row).as_str())
    }

    #[test]
    fn capture_rows_padded_fills_every_row_to_the_pane_width() {
        // The compositor concatenates rows to splice panes side by side, so a
        // short row must be padded or the next pane slides left into the gap.
        let rows = capture_rows_padded(b"ab\nlonger\n", 8, 3);
        assert_eq!(rows.len(), 3, "one entry per pane row, blanks included");
        for (i, row) in rows.iter().enumerate() {
            assert_eq!(visible_width(row), 8, "row {i} not padded: {row:?}");
        }
        assert!(rows[0].contains("ab"));
        assert!(rows[1].contains("longer"));
    }

    #[test]
    fn capture_rows_padded_unstaircases_bare_lf_input() {
        // Same hazard `lf_to_crlf` fixes for the live seed: `capture-pane`
        // joins rows with a bare LF, which would staircase each pane row off
        // the previous one's end column.
        let rows = capture_rows_padded(b"line-1\nline-2\n", 10, 2);
        let plain: Vec<String> = rows
            .iter()
            .map(|r| crate::tmux::utils::strip_ansi(r))
            .collect();
        assert_eq!(plain[0].trim_end(), "line-1");
        assert_eq!(plain[1].trim_end(), "line-2", "row 1 staircased");
    }

    #[test]
    fn capture_rows_padded_resets_style_before_padding() {
        // A row ending in a background fill must not bleed that colour across
        // the border into the pane beside it.
        let rows = capture_rows_padded(b"\x1b[41mred", 8, 1);
        assert_eq!(visible_width(&rows[0]), 8);
        assert!(
            rows[0].ends_with("\x1b[0m     "),
            "padding not reset: {:?}",
            rows[0]
        );
    }

    #[test]
    fn capture_rows_padded_counts_a_trailing_wide_glyph_as_two_columns() {
        // A wide glyph's continuation cell holds no contents and, unstyled, no
        // style, so counting one column per occupied cell under-counts the row
        // by one. The padding step then appended a space to a row that already
        // filled its pane, making it `cols + 1` wide and shifting every pane to
        // its right by a column.
        let rows = capture_rows_padded("ab漢".as_bytes(), 4, 1);
        assert_eq!(
            visible_width(&rows[0]),
            4,
            "row should exactly fill the pane: {:?}",
            rows[0]
        );
        assert!(
            !rows[0].ends_with(' '),
            "no padding belongs on a row that already fills its width: {:?}",
            rows[0]
        );

        // The same glyph with room to spare still pads, to the right total.
        let rows = capture_rows_padded("ab漢".as_bytes(), 7, 1);
        assert_eq!(visible_width(&rows[0]), 7, "{:?}", rows[0]);

        // A wide glyph split by the pane edge cannot push the count past `cols`.
        let rows = capture_rows_padded("abc漢".as_bytes(), 4, 2);
        for (i, r) in rows.iter().enumerate() {
            assert_eq!(visible_width(r), 4, "row {i}: {r:?}");
        }
    }

    #[test]
    fn capture_rows_padded_survives_a_one_row_pane_that_wraps() {
        // `resize-pane -y 1` is a real layout, and vt100 panics on a wrapping
        // one-row grid, so this must come back with a single padded row.
        let rows = capture_rows_padded(b"keep", 3, 1);
        assert_eq!(rows.len(), 1);
        assert_eq!(visible_width(&rows[0]), 3);
    }

    #[test]
    fn capture_rows_padded_truncates_content_wider_than_the_pane() {
        // Content wider than the pane wraps inside the parser rather than
        // overflowing the row and shifting the neighbour.
        let rows = capture_rows_padded(b"abcdefgh", 4, 2);
        assert_eq!(visible_width(&rows[0]), 4);
        assert_eq!(visible_width(&rows[1]), 4);
    }

    #[test]
    fn lf_to_crlf_unstaircases_seed_rows() {
        // capture-pane joins rows with bare LF; fed raw, the vt100 parser
        // staircases each row off the previous one's end column. lf_to_crlf
        // must make every row start at column 0 (regression: an idle/parked
        // prompt whose seed never gets a live repaint rendered staircased,
        // putting the cursor on the wrong row).
        let raw = b"line-1\nline-2\nREADY> ";
        let mut staircased = vt100::Parser::new(6, 40, 0);
        staircased.process(raw);
        assert_eq!(
            staircased.screen().cell(1, 0).map(|c| c.contents()),
            Some(""),
            "control: bare LF should staircase (row 1 col 0 empty)"
        );

        let mut fixed = vt100::Parser::new(6, 40, 0);
        fixed.process(&lf_to_crlf(raw));
        assert_eq!(
            fixed.screen().cell(0, 0).map(|c| c.contents()),
            Some("l"),
            "row 0 starts at col 0"
        );
        assert_eq!(
            fixed.screen().cell(1, 0).map(|c| c.contents()),
            Some("l"),
            "row 1 must start at col 0, not staircase"
        );
        assert_eq!(
            fixed.screen().cell(2, 0).map(|c| c.contents()),
            Some("R"),
            "prompt row starts at col 0"
        );
    }

    #[test]
    fn lf_to_crlf_leaves_existing_crlf_alone() {
        assert_eq!(lf_to_crlf(b"a\r\nb"), b"a\r\nb");
        assert_eq!(lf_to_crlf(b"a\nb"), b"a\r\nb");
    }

    #[test]
    fn strip_trailing_row_terminator_drops_only_the_last_newline() {
        // Only the single terminating newline goes; the padded blank rows stay
        // so the visible screen keeps its true vertical position.
        assert_eq!(
            strip_trailing_row_terminator(b"line-1\nREADY> \n\n\n"),
            b"line-1\nREADY> \n\n"
        );
        // A CRLF terminator drops both bytes.
        assert_eq!(strip_trailing_row_terminator(b"a\r\nb\r\n"), b"a\r\nb");
        // No terminator: unchanged.
        assert_eq!(strip_trailing_row_terminator(b"READY>"), b"READY>");
        assert_eq!(strip_trailing_row_terminator(b""), b"");
    }

    #[test]
    fn seed_places_cursor_at_queried_position_not_end_of_content() {
        // Regression for #2902: a full-grid body (nothing to trim) plus a real
        // cursor position that differs from the end of the seeded content. The
        // seeded parser must land the cursor where tmux reported it, not
        // bottom-right where the last replayed glyph ended.
        let rows: u16 = 6;
        let cols: u16 = 20;
        // Six full rows, so the parser cursor would otherwise strand at the
        // bottom-right after the last glyph.
        let body = b"row0-full-content\nrow1-full-content\nrow2-full-content\nrow3-full-content\nrow4-full-content\nrow5-full-content\n";
        let state = PaneSeedState {
            cursor_x: 3,
            cursor_y: 1,
            cursor_visible: true,
            ..Default::default()
        };
        let mut p = vt100::Parser::new(rows, cols, SCROLLBACK_LINES);
        p.process(&assemble_seed_stream(body, &state, rows));

        assert_eq!(
            p.screen().cursor_position(),
            (1, 3),
            "cursor must sit at the queried (row 1, col 3), not end-of-content"
        );
        assert!(
            !p.screen().hide_cursor(),
            "cursor_flag=1 must show the cursor"
        );
        // The faithful body is still there: row 0 was not scrolled off by a
        // stray trailing newline.
        assert!(
            p.screen().contents().contains("row0-full-content"),
            "top row must survive (no over-scroll):\n{}",
            p.screen().contents()
        );
    }

    #[test]
    fn seed_hides_cursor_when_pane_hid_it() {
        // An app that parked its hardware cursor (DECTCEM off) reports
        // cursor_flag=0; the seed must hide the parser cursor to match, instead
        // of a fresh parser's visible-by-default caret (issue #2902).
        let state = PaneSeedState {
            cursor_x: 0,
            cursor_y: 0,
            cursor_visible: false,
            ..Default::default()
        };
        let mut p = vt100::Parser::new(4, 10, 0);
        p.process(&assemble_seed_stream(b"hi\n", &state, 4));
        assert!(
            p.screen().hide_cursor(),
            "cursor_flag=0 must hide the seeded cursor"
        );
    }

    #[test]
    fn seed_cursor_row_is_visible_screen_relative_with_scrollback() {
        // With scrollback seeded, the parser's visible screen is the LAST rows
        // of the grid, and history scrolls off the top. tmux reports the cursor
        // relative to the visible pane, so the CUP must land there regardless of
        // how deep the scrollback is.
        let rows: u16 = 4;
        let cols: u16 = 12;
        // Ten rows into a 4-row screen: six scroll into history, the last four
        // are the visible screen.
        let mut body = Vec::new();
        for i in 0..10 {
            body.extend_from_slice(format!("HL{i:02}\n").as_bytes());
        }
        let state = PaneSeedState {
            cursor_x: 2,
            cursor_y: 1,
            cursor_visible: true,
            ..Default::default()
        };
        let mut p = vt100::Parser::new(rows, cols, SCROLLBACK_LINES);
        p.process(&assemble_seed_stream(&body, &state, rows));
        assert_eq!(
            p.screen().cursor_position(),
            (1, 2),
            "cursor row is visible-screen-relative, not counted from the top of history"
        );
        // The visible screen shows the newest rows (HL06..HL09), oldest in
        // history.
        assert!(
            p.screen().contents().contains("HL09"),
            "newest row must be on the visible screen:\n{}",
            p.screen().contents()
        );
    }

    #[test]
    fn parse_seed_state_reads_extended_probe_fields() {
        // The probe line carries the drift-detector fields (history_size,
        // pane_height, pane_width) after the mode/cursor fields; all must
        // parse.
        let s = parse_seed_state("1 0 1 0 7 12 0 1 345 48 120");
        assert!(s.alt && !s.mouse && s.mouse_sgr && !s.mouse_all);
        assert_eq!((s.cursor_x, s.cursor_y), (7, 12));
        assert!(!s.cursor_visible && s.app_cursor);
        assert_eq!(
            (s.history_size, s.pane_height, s.pane_width),
            (345, 48, 120)
        );
        // A truncated line falls back to the old defaults instead of erroring,
        // so a probe against an odd tmux build still seeds something usable.
        let short = parse_seed_state("0 0 0 0 3 4");
        assert_eq!((short.cursor_x, short.cursor_y), (3, 4));
        assert!(short.cursor_visible);
        assert_eq!(
            (short.history_size, short.pane_height, short.pane_width),
            (0, 0, 0)
        );
    }

    #[test]
    fn split_seed_capture_separates_body_and_probe() {
        // The probe rides the same tmux invocation as the capture and lands as
        // the LAST output line. The body must survive byte-for-byte, blank
        // padded rows included, with its own trailing newline intact (that is
        // what `strip_trailing_row_terminator` expects to drop).
        let raw = b"row-a\n\n\nrow-d\n0 0 0 0 5 3 1 0 12 24\n";
        let (body, probe) = split_seed_capture(raw);
        assert_eq!(body, b"row-a\n\n\nrow-d\n");
        let post = parse_seed_state(probe);
        assert_eq!((post.cursor_x, post.cursor_y), (5, 3));
        assert_eq!((post.history_size, post.pane_height), (12, 24));

        // No capture rows at all (a zero-height oddity): the single line is
        // the probe, the body is empty.
        let (body, probe) = split_seed_capture(b"0 0 0 0 1 2 1 0 0 5\n");
        assert!(body.is_empty());
        assert_eq!(parse_seed_state(probe).cursor_y, 2);

        assert_eq!(split_seed_capture(b""), (&b""[..], ""));
    }

    #[test]
    fn is_probe_line_rejects_swallowed_capture_rows() {
        // A chained `capture-pane ; display-message` exits 0 even when the
        // display-message half silently fails (pane died mid-chain, verified
        // on tmux 3.6), so the split can hand back a capture row where the
        // probe belongs. The gate must reject anything that isn't the probe's
        // exact all-numeric field shape.
        let fields = SEED_STATE_FMT.split_whitespace().count();
        let probe = vec!["7"; fields].join(" ");
        assert!(is_probe_line(&probe));
        // Shell-ish pane content.
        assert!(!is_probe_line("$ cargo build --release"));
        assert!(!is_probe_line("zsh: command not found: python"));
        // Numeric but truncated (an old tmux missing a format variable, or a
        // half-written line).
        assert!(!is_probe_line(&vec!["1"; fields - 1].join(" ")));
        // One extra field is just as wrong as one missing.
        assert!(!is_probe_line(&vec!["1"; fields + 1].join(" ")));
        assert!(!is_probe_line(""));
    }

    #[test]
    fn seed_probe_agreement_detects_drift() {
        // `capture_seed_snapshot` accepts a snapshot only when the probes
        // bracketing the capture compare equal; every drift a mid-seed pane can
        // exhibit must break equality so the seed retries instead of pairing a
        // stale cursor with newer cells.
        let base = parse_seed_state("0 0 0 0 10 20 1 0 100 40 80");
        assert_eq!(base, parse_seed_state("0 0 0 0 10 20 1 0 100 40 80"));
        // Cursor moved (an echo, a CUP).
        assert_ne!(base, parse_seed_state("0 0 0 0 11 20 1 0 100 40 80"));
        // Scrolled with the cursor pinned to the same row: only history grew.
        assert_ne!(base, parse_seed_state("0 0 0 0 10 20 1 0 101 40 80"));
        // Alt-screen flip (a full-screen app starting or quitting).
        assert_ne!(base, parse_seed_state("1 0 0 0 10 20 1 0 100 40 80"));
        // Resize mid-seed changes the cursor's coordinate space.
        assert_ne!(base, parse_seed_state("0 0 0 0 10 20 1 0 100 41 80"));
        // Width-only resize rewraps the body while height, history, and cursor
        // can all compare equal.
        assert_ne!(base, parse_seed_state("0 0 0 0 10 20 1 0 100 40 79"));
        // DECTCEM toggle (app showed/hid the caret between the probes).
        assert_ne!(base, parse_seed_state("0 0 0 0 10 20 0 0 100 40 80"));
    }

    /// A hand-built channel (no tmux, no forwarder) for registry / sample
    /// tests. `alive` starts false; flip it via the returned handle.
    fn dummy_channel(name: &str, dir: &std::path::Path) -> (Arc<VtChannel>, Arc<AtomicBool>) {
        let alive = Arc::new(AtomicBool::new(false));
        let ch = Arc::new(VtChannel {
            name: name.to_string(),
            sample_cache: Mutex::new(None),
            transport: VtTransport::Tmux(Box::new(TmuxVtState {
                target: format!("={name}:^.0"),
                parser: Arc::new(Mutex::new(vt100::Parser::new(4, 20, SCROLLBACK_LINES))),
                stream: Arc::new(Mutex::new(None)),
                app_cursor: Arc::new(AtomicBool::new(false)),
                alive: alive.clone(),
                wakeup: Arc::new(Mutex::new(None)),
                clipboard: Arc::new(Mutex::new(None)),
                chunk_seq: Arc::new(AtomicU64::new(0)),
                last_chunk_ms: Arc::new(AtomicU64::new(0)),
                prev_gap_ms: Arc::new(AtomicU64::new(u64::MAX)),
                sync_update_active: Arc::new(AtomicBool::new(false)),
                grid_gen: Arc::new(AtomicU64::new(0)),
                seed_epoch: Arc::new(AtomicU64::new(0)),
                sock_dir: dir.to_path_buf(),
                sock_path: dir.join("s.sock"),
                stop: Arc::new(AtomicBool::new(false)),
                reader: Mutex::new(None),
                cols: AtomicU16::new(20),
                rows: AtomicU16::new(4),
                last_size_check: Mutex::new(Instant::now()),
                pending_drift: Mutex::new(None),
                last_owner_hb: Mutex::new(Instant::now()),
            })),
        });
        (ch, alive)
    }

    #[test]
    fn sample_rows_padded_renders_the_visible_grid_at_the_requested_rectangle() {
        // The live composite asks for pane 0's rectangle as tmux reports it,
        // which can differ from the grid's own size mid-resize. Every returned
        // row must occupy exactly the requested width, and there must be
        // exactly the requested number of them, or the panes spliced to the
        // right of this one shift.
        let name = format!("aoe_test_vt_padded_{}", std::process::id());
        let dir = tempfile::tempdir().expect("tempdir");
        let (ch, _alive) = dummy_channel(&name, dir.path());
        // Grid is 4 rows x 20 cols (see `dummy_channel`).
        ch.tmux_state()
            .parser
            .lock()
            .unwrap()
            .process(b"hello\r\nworld\r\n\x1b[41mfilled");

        // Exact rectangle.
        let (rows, cursor) = ch.sample_rows_padded(20, 4).expect("sample");
        assert_eq!(rows.len(), 4);
        for (i, r) in rows.iter().enumerate() {
            assert_eq!(
                crate::tmux::utils::strip_ansi(r).chars().count(),
                20,
                "row {i} not padded to width: {r:?}"
            );
        }
        assert!(crate::tmux::utils::strip_ansi(&rows[0]).starts_with("hello"));
        assert!(crate::tmux::utils::strip_ansi(&rows[1]).starts_with("world"));
        // Cursor comes straight off the grid and is always trustworthy.
        assert!(cursor.position_reliable);

        // Narrower and shorter than the grid: truncate, never overflow.
        let (rows, _) = ch.sample_rows_padded(6, 2).expect("sample");
        assert_eq!(rows.len(), 2);
        for r in &rows {
            assert_eq!(crate::tmux::utils::strip_ansi(r).chars().count(), 6);
        }

        // Taller than the grid (tmux says the pane grew before the grid caught
        // up): the extra rows are blank filler at the right width, not rows
        // borrowed from elsewhere.
        let (rows, _) = ch.sample_rows_padded(10, 6).expect("sample");
        assert_eq!(rows.len(), 6);
        for (i, r) in rows.iter().enumerate() {
            let plain = crate::tmux::utils::strip_ansi(r);
            assert_eq!(plain.chars().count(), 10, "row {i}: {r:?}");
            if i >= 4 {
                assert!(plain.trim().is_empty(), "row {i} should be filler: {r:?}");
            }
        }
    }

    #[test]
    fn acquire_does_not_reuse_a_dead_channel() {
        // Regression for the session-restart corpse: kill_clean recreates the
        // tmux session under the same name, the old channel dies, but a
        // surviving viewer's Arc keeps it registered. `acquire` must refuse
        // the dead entry (pre-fix it returned it, stranding every new viewer
        // on the capture fallback and re-pinning the corpse in the registry).
        let name = format!("aoe_test_vt_dead_{}", std::process::id());
        let dir = tempfile::tempdir().expect("tempdir");
        let (dead, _alive) = dummy_channel(&name, dir.path());
        REGISTRY
            .lock()
            .unwrap()
            .insert(name.clone(), Arc::downgrade(&dead));

        // With no real pane to arm against, a correct `acquire` reports None
        // rather than handing back the corpse.
        let got = VtChannel::acquire(&name);
        assert!(
            got.is_none_or(|c| c.is_alive()),
            "acquire must never return a dead channel"
        );

        REGISTRY.lock().unwrap().remove(&name);
    }

    #[test]
    fn concurrent_acquire_for_one_session_serializes_without_deadlock() {
        // Two racing acquires for the same (nonexistent) session must both
        // come back (None here, since there is no pane to arm), not deadlock
        // on the per-session arm lock, and a dead registry entry must not
        // wedge the serialized path either.
        let name = format!("aoe_test_vt_race_{}", std::process::id());
        let dir = tempfile::tempdir().expect("tempdir");
        let (dead, _alive) = dummy_channel(&name, dir.path());
        REGISTRY
            .lock()
            .unwrap()
            .insert(name.clone(), Arc::downgrade(&dead));

        let n1 = name.clone();
        let t1 = std::thread::spawn(move || VtChannel::acquire(&n1));
        let n2 = name.clone();
        let t2 = std::thread::spawn(move || VtChannel::acquire(&n2));
        let r1 = t1.join().expect("thread 1");
        let r2 = t2.join().expect("thread 2");
        assert!(
            r1.is_none_or(|c| c.is_alive()) && r2.is_none_or(|c| c.is_alive()),
            "neither racer may receive a dead channel"
        );
        // Finished arm locks are pruned by the next acquire (the last
        // finisher retains only its own): after an unrelated acquire runs,
        // the raced session's lock must be gone from the map.
        let other = format!("aoe_test_vt_race_other_{}", std::process::id());
        let _ = VtChannel::acquire(&other);
        assert!(
            !ARM_LOCKS.lock().unwrap().contains_key(&name),
            "arm locks must prune once no acquire is in flight"
        );

        REGISTRY.lock().unwrap().remove(&name);
    }

    #[test]
    fn sample_serves_cache_until_grid_gen_bumps() {
        // The cache must key on the grid generation: same gen => cached
        // assembly (even if the parser has quietly advanced, the reader
        // always bumps gen first in real operation); bumped gen => fresh
        // assembly. `reconcile_grid` stays quiescent here because
        // `last_size_check` is fresh, so no tmux fork runs.
        let name = format!("aoe_test_vt_cache_{}", std::process::id());
        let dir = tempfile::tempdir().expect("tempdir");
        let (ch, _alive) = dummy_channel(&name, dir.path());

        ch.tmux_state().parser.lock().unwrap().process(b"one");
        ch.tmux_state().grid_gen.fetch_add(1, Ordering::Relaxed);
        let (first, _) = ch.sample(4).expect("complete frame");
        assert!(first.contains("one"), "fresh assembly:\n{first:?}");

        // Advance the parser WITHOUT bumping gen: the cache must still serve
        // the old frame (this is what makes an idle pane's cadence cheap).
        ch.tmux_state().parser.lock().unwrap().process(b" two");
        let (cached, _) = ch.sample(4).expect("complete frame");
        assert!(
            !cached.contains("two"),
            "same generation must serve the cached assembly:\n{cached:?}"
        );

        // Bump gen (what the reader does per chunk): fresh assembly.
        ch.tmux_state().grid_gen.fetch_add(1, Ordering::Relaxed);
        let (fresh, _) = ch.sample(4).expect("complete frame");
        assert!(
            fresh.contains("two"),
            "bumped generation must reassemble:\n{fresh:?}"
        );

        // A different window size also misses the cache.
        let (wider, _) = ch.sample(3).expect("complete frame");
        assert!(wider.contains("two"), "window change must reassemble");
    }

    #[test]
    fn seed_resets_sgr_after_trailing_dim_footer_so_first_typed_char_is_not_gray() {
        // Reproduces typing after a seed/resync when the pane's bottom footer
        // ends with SGR 2 (dim) or SGR 90 (gray) and no trailing reset.
        let body = b"\x1b[94m>\x1b[39m \n\x1b[90m-----\n? for shortcuts\x1b[2m\x1b[39m status\n";
        let state = PaneSeedState {
            alt: false,
            mouse: false,
            mouse_sgr: false,
            mouse_all: false,
            cursor_x: 2,
            cursor_y: 0,
            cursor_visible: true,
            app_cursor: false,
            history_size: 0,
            pane_height: 3,
            pane_width: 40,
        };
        let stream = assemble_seed_stream(body, &state, 3);
        let mut p = vt100::Parser::new(3, 40, 0);
        p.process(&stream);
        // Simulate typing the first character without an explicit SGR prefix.
        p.process(b"h");
        let cell = p.screen().cell(0, 2).expect("typed cell");
        assert_eq!(cell.contents(), "h");
        assert!(!cell.dim(), "first typed char must not inherit footer dim");
        assert_eq!(
            cell.fgcolor(),
            vt100::Color::Default,
            "first typed char must not inherit footer gray fg"
        );
    }

    #[test]
    fn apply_known_resize_updates_parser_size_and_clears_sample_cache_immediately() {
        let name = format!("aoe_test_vt_known_resize_{}", std::process::id());
        let dir = tempfile::tempdir().expect("tempdir");
        let (ch, alive) = dummy_channel(&name, dir.path());
        alive.store(true, Ordering::Relaxed);

        ch.tmux_state()
            .parser
            .lock()
            .unwrap()
            .process(b"hello world");
        ch.tmux_state().grid_gen.fetch_add(1, Ordering::Relaxed);
        let _ = ch.sample(4).expect("initial sample populates cache");
        assert!(ch.sample_cache.lock().unwrap().is_some());

        ch.apply_known_resize(64, 18);
        assert_eq!(ch.tmux_state().cols.load(Ordering::Relaxed), 64);
        assert_eq!(ch.tmux_state().rows.load(Ordering::Relaxed), 18);
        assert!(ch.sample_cache.lock().unwrap().is_none());
        let (rows, cols) = ch.tmux_state().parser.lock().unwrap().screen().size();
        assert_eq!((cols, rows), (64, 18));
    }

    #[test]
    fn sample_never_exposes_an_incomplete_synchronized_frame() {
        let name = format!("aoe_test_vt_sync_gate_{}", std::process::id());
        let dir = tempfile::tempdir().expect("tempdir");
        let (ch, _alive) = dummy_channel(&name, dir.path());

        ch.tmux_state()
            .parser
            .lock()
            .unwrap()
            .process(b"stable frame");
        ch.tmux_state().grid_gen.fetch_add(1, Ordering::Relaxed);
        let (stable, _) = ch.sample(4).expect("stable frame is publishable");
        assert!(stable.contains("stable frame"));

        // Mirror the reader's ordering: close the publication gate before
        // applying the first destructive chunk, then bump the generation.
        ch.tmux_state()
            .sync_update_active
            .store(true, Ordering::Release);
        ch.tmux_state()
            .parser
            .lock()
            .unwrap()
            .process(b"\x1b[2J\x1b[Hpartial");
        ch.tmux_state().grid_gen.fetch_add(1, Ordering::Relaxed);
        assert!(
            ch.sample(4).is_none(),
            "the main preview sampler must retain its last complete frame"
        );
        assert!(
            ch.sample_rows_padded(20, 4).is_none(),
            "the split-pane compositor must obey the same gate"
        );

        // The closing chunk is fully parsed before the reader opens the gate.
        ch.tmux_state()
            .parser
            .lock()
            .unwrap()
            .process(b"\x1b[2J\x1b[Hcomplete frame");
        ch.tmux_state().grid_gen.fetch_add(1, Ordering::Relaxed);
        ch.tmux_state()
            .sync_update_active
            .store(false, Ordering::Release);
        let (complete, _) = ch.sample(4).expect("closed frame is publishable");
        assert!(complete.contains("complete frame"));
        assert!(!complete.contains("partial"));
    }

    #[test]
    fn seed_replays_application_cursor_mode() {
        // `#{keypad_cursor_flag}` reports DECCKM; the seed must replay it so a
        // channel armed while an app is already in application-cursor mode
        // (vim, a full-screen agent) encodes arrows as `ESC O A` from the
        // first keystroke, instead of misencoding until the app re-emits the
        // mode. This also pins the vt100 primitive: `ESC [ ? 1 h` must
        // surface as `application_cursor()`, which is what `seed_parser`
        // stores into the channel's input-path flag.
        let on = PaneSeedState {
            app_cursor: true,
            ..Default::default()
        };
        let mut p = vt100::Parser::new(4, 10, 0);
        p.process(&assemble_seed_stream(b"hi\n", &on, 4));
        assert!(
            p.screen().application_cursor(),
            "keypad_cursor_flag=1 must seed DECCKM"
        );

        let off = PaneSeedState::default();
        let mut p = vt100::Parser::new(4, 10, 0);
        p.process(&assemble_seed_stream(b"hi\n", &off, 4));
        assert!(
            !p.screen().application_cursor(),
            "keypad_cursor_flag=0 must leave DECCKM off"
        );
    }

    #[test]
    fn reader_bumps_grid_gen_per_chunk() {
        use std::io::Write;

        // The sample cache keys on the grid generation; every parsed chunk
        // must bump it, or a stale cached assembly would be served after new
        // output landed.
        let dir = tempfile::tempdir().expect("tempdir");
        let sock = dir.path().join("s.sock");
        let listener = UnixListener::bind(&sock).expect("bind");
        let stop = Arc::new(AtomicBool::new(false));
        let grid_gen = Arc::new(AtomicU64::new(0));
        let ctx = ReaderCtx {
            parser: Arc::new(Mutex::new(vt100::Parser::new(24, 80, 0))),
            stop: stop.clone(),
            seeded: Arc::new(AtomicBool::new(true)),
            stream: Arc::new(Mutex::new(None)),
            app_cursor: Arc::new(AtomicBool::new(false)),
            alive: Arc::new(AtomicBool::new(false)),
            wakeup: Arc::new(Mutex::new(None)),
            clipboard: Arc::new(Mutex::new(None)),
            chunk_seq: Arc::new(AtomicU64::new(0)),
            last_chunk_ms: Arc::new(AtomicU64::new(0)),
            prev_gap_ms: Arc::new(AtomicU64::new(u64::MAX)),
            sync_update_active: Arc::new(AtomicBool::new(false)),
            grid_gen: grid_gen.clone(),
            seed_epoch: Arc::new(AtomicU64::new(0)),
        };
        let reader = std::thread::spawn(move || run_reader(listener, ctx));
        let mut conn = UnixStream::connect(&sock).expect("connect");
        conn.write_all(b"first-chunk").expect("write");

        let deadline = Instant::now() + Duration::from_secs(5);
        while grid_gen.load(Ordering::Relaxed) < 1 {
            assert!(Instant::now() < deadline, "reader never bumped grid_gen");
            std::thread::sleep(Duration::from_millis(2));
        }

        stop.store(true, Ordering::Relaxed);
        drop(conn);
        let _ = reader.join();
    }

    #[test]
    fn grid_content_preserves_color() {
        // SGR 31 (red fg) on "X" must round-trip as an SGR escape, not a bare
        // cursor move, so colour survives into the preview.
        let mut p = vt100::Parser::new(2, 20, 0);
        p.process(b"\x1b[31mX\x1b[0m");
        let (content, _) = grid_content(&mut p, 2, 20, 2);
        assert!(content.contains('X'), "glyph missing:\n{content:?}");
        assert!(
            content.contains("\x1b[31m") || content.contains("31m"),
            "red foreground lost:\n{content:?}"
        );
    }

    #[test]
    fn grid_content_keeps_trailing_styled_fill() {
        // "Hi" then a blue background erased to the end of the line (`ESC[K`
        // with a bg set): cols 2..10 carry a bgcolor but no glyph, like a status
        // bar or selection that runs to the right edge. They must survive as
        // coloured spaces, not be trimmed as if blank.
        let mut p = vt100::Parser::new(2, 10, 0);
        p.process(b"Hi\x1b[44m\x1b[K");
        let (content, _) = grid_content(&mut p, 2, 10, 2);
        let first = content.split('\n').next().unwrap_or("");
        assert!(
            first.contains("44m"),
            "trailing background fill dropped:\n{content:?}"
        );
        assert!(
            first.matches(' ').count() >= 8,
            "trailing fill should keep its eight cells as spaces:\n{content:?}"
        );
    }

    #[test]
    fn reader_pokes_registered_wakeup_on_grid_change() {
        use std::io::Write;

        // Drive run_reader against a raw socket pair (posing as the
        // pipe-pane forwarder), no tmux needed. This pins the echo-latency
        // wiring: pane output must poke the registered wakeup so the TUI
        // capture worker samples immediately instead of waiting out its poll
        // interval.
        let dir = tempfile::tempdir().expect("tempdir");
        let sock = dir.path().join("s.sock");
        let listener = UnixListener::bind(&sock).expect("bind");
        let parser = Arc::new(Mutex::new(vt100::Parser::new(24, 80, 0)));
        let stop = Arc::new(AtomicBool::new(false));
        let stream: Arc<Mutex<Option<UnixStream>>> = Arc::new(Mutex::new(None));
        let alive = Arc::new(AtomicBool::new(false));
        let wakeup_slot: Arc<Mutex<Option<ChangeWakeup>>> = Arc::new(Mutex::new(None));
        let ctx = ReaderCtx {
            parser: parser.clone(),
            stop: stop.clone(),
            // Seeded upfront: this test has no capture-pane seed to wait for.
            seeded: Arc::new(AtomicBool::new(true)),
            stream,
            app_cursor: Arc::new(AtomicBool::new(false)),
            alive: alive.clone(),
            wakeup: wakeup_slot.clone(),
            clipboard: Arc::new(Mutex::new(None)),
            chunk_seq: Arc::new(AtomicU64::new(0)),
            last_chunk_ms: Arc::new(AtomicU64::new(0)),
            prev_gap_ms: Arc::new(AtomicU64::new(u64::MAX)),
            sync_update_active: Arc::new(AtomicBool::new(false)),
            grid_gen: Arc::new(AtomicU64::new(0)),
            seed_epoch: Arc::new(AtomicU64::new(0)),
        };
        let reader = std::thread::spawn(move || run_reader(listener, ctx));
        let mut conn = UnixStream::connect(&sock).expect("connect");

        let pair: ChangeWakeup = Arc::new((Mutex::new(()), Condvar::new()));
        *wakeup_slot.lock().unwrap() = Some(pair.clone());
        // Hold the parker's mutex BEFORE writing: the reader's notify takes
        // the same lock, so the wakeup cannot fire into the gap between this
        // write and the wait below (i.e. the wait result is deterministic).
        let guard = pair.0.lock().unwrap();
        conn.write_all(b"echo-marker").expect("write pane output");
        let (wake_guard, res) = pair
            .1
            .wait_timeout(guard, Duration::from_secs(5))
            .expect("wait");
        // Release the pair's mutex before joining: the reader's exit path
        // notifies the wakeup one last time (death), and that notify takes
        // this same lock. Holding it across `join` would deadlock.
        drop(wake_guard);
        assert!(
            !res.timed_out(),
            "a grid change must poke the registered wakeup"
        );
        // The wake postdates the parse (notify runs after the parser lock is
        // released), so the change is already in the grid.
        assert!(
            parser
                .lock()
                .unwrap()
                .screen()
                .contents()
                .contains("echo-marker"),
            "pane bytes must land in the grid before the wakeup fires"
        );

        stop.store(true, Ordering::Relaxed);
        drop(conn);
        let _ = reader.join();
    }

    #[test]
    fn reader_withholds_a_split_synchronized_frame_until_close() {
        use std::io::Write;

        let dir = tempfile::tempdir().expect("tempdir");
        let sock = dir.path().join("s.sock");
        let listener = UnixListener::bind(&sock).expect("bind");
        let parser = Arc::new(Mutex::new(vt100::Parser::new(24, 80, 0)));
        let stop = Arc::new(AtomicBool::new(false));
        let sync_update_active = Arc::new(AtomicBool::new(false));
        let grid_gen = Arc::new(AtomicU64::new(0));
        let wakeup_slot: Arc<Mutex<Option<ChangeWakeup>>> = Arc::new(Mutex::new(None));
        let prev_gap_ms = Arc::new(AtomicU64::new(0));
        let ctx = ReaderCtx {
            parser: parser.clone(),
            stop: stop.clone(),
            seeded: Arc::new(AtomicBool::new(true)),
            stream: Arc::new(Mutex::new(None)),
            app_cursor: Arc::new(AtomicBool::new(false)),
            alive: Arc::new(AtomicBool::new(false)),
            wakeup: wakeup_slot.clone(),
            clipboard: Arc::new(Mutex::new(None)),
            chunk_seq: Arc::new(AtomicU64::new(0)),
            last_chunk_ms: Arc::new(AtomicU64::new(0)),
            prev_gap_ms: prev_gap_ms.clone(),
            sync_update_active: sync_update_active.clone(),
            grid_gen: grid_gen.clone(),
            seed_epoch: Arc::new(AtomicU64::new(0)),
        };
        let reader = std::thread::spawn(move || run_reader(listener, ctx));
        let mut conn = UnixStream::connect(&sock).expect("connect");

        let pair: ChangeWakeup = Arc::new((Mutex::new(()), Condvar::new()));
        *wakeup_slot.lock().unwrap() = Some(pair.clone());

        // Hold the wake mutex across the first write. A correct reader never
        // tries to notify for this partial frame; if it does, the notify blocks
        // here until wait_timeout opens the mutex and the test observes it.
        let guard = pair.0.lock().unwrap();
        conn.write_all(b"\x1b[?2026h\x1b[2J\x1b[Hpartial")
            .expect("write frame start");
        let deadline = Instant::now() + Duration::from_secs(5);
        while grid_gen.load(Ordering::Relaxed) < 1 {
            assert!(Instant::now() < deadline, "reader never parsed frame start");
            std::thread::sleep(Duration::from_millis(1));
        }
        assert!(sync_update_active.load(Ordering::Acquire));
        let (guard, early_wake) = pair
            .1
            .wait_timeout(guard, Duration::from_millis(20))
            .expect("wait for forbidden intermediate wake");
        assert!(
            early_wake.timed_out(),
            "an incomplete synchronized frame must not wake a sampler"
        );
        drop(guard);

        // The closing marker completes parsing first, opens the publication
        // gate, classifies the frame as stable (no heuristic 6ms hold), and
        // wakes exactly once for immediate sampling.
        let guard = pair.0.lock().unwrap();
        conn.write_all(b" complete\x1b[?2026l")
            .expect("write frame end");
        let (guard, close_wake) = pair
            .1
            .wait_timeout(guard, Duration::from_secs(5))
            .expect("wait for completed-frame wake");
        drop(guard);
        assert!(
            !close_wake.timed_out(),
            "closing marker must wake the sampler"
        );
        assert!(!sync_update_active.load(Ordering::Acquire));
        assert_eq!(
            prev_gap_ms.load(Ordering::Relaxed),
            u64::MAX,
            "an authoritative frame close must bypass the heuristic debounce"
        );
        assert!(
            parser
                .lock()
                .unwrap()
                .screen()
                .contents()
                .contains("partial complete"),
            "the wake must postdate the complete parser update"
        );

        stop.store(true, Ordering::Relaxed);
        drop(conn);
        let _ = reader.join();
    }

    #[test]
    fn osc52_scanner_extracts_bel_and_st_terminated_writes() {
        // "hello" = aGVsbG8=
        let mut s = Osc52Scanner::new();
        assert_eq!(
            s.feed(b"before\x1b]52;c;aGVsbG8=\x07after"),
            Some("hello".to_string())
        );
        let mut s = Osc52Scanner::new();
        assert_eq!(
            s.feed(b"\x1b]52;c;aGVsbG8=\x1b\\"),
            Some("hello".to_string())
        );
        // Unpadded base64 ("hi" = aGk) must decode too.
        let mut s = Osc52Scanner::new();
        assert_eq!(s.feed(b"\x1b]52;c;aGk\x07"), Some("hi".to_string()));
        // Empty targets field (`52;;`) is the spec's shorthand for `c`.
        let mut s = Osc52Scanner::new();
        assert_eq!(s.feed(b"\x1b]52;;aGVsbG8=\x07"), Some("hello".to_string()));
    }

    #[test]
    fn osc52_scanner_survives_arbitrary_chunk_splits() {
        // pipe-pane delivers reads at arbitrary boundaries; a copy split at
        // every byte position must still extract.
        let seq = b"noise\x1b]52;c;aGVsbG8=\x07more";
        for split in 1..seq.len() {
            let mut s = Osc52Scanner::new();
            let first = s.feed(&seq[..split]);
            let second = s.feed(&seq[split..]);
            assert_eq!(
                first.or(second),
                Some("hello".to_string()),
                "split at byte {split} lost the copy"
            );
        }
    }

    #[test]
    fn osc52_scanner_skips_queries_and_empty_writes() {
        // A query asks the terminal to REPLY with the clipboard; forwarding
        // it as a write (empty pbcopy/xclip input) would CLEAR the host
        // clipboard. Same for an explicit empty payload.
        let mut s = Osc52Scanner::new();
        assert_eq!(s.feed(b"\x1b]52;c;?\x07"), None);
        let mut s = Osc52Scanner::new();
        assert_eq!(s.feed(b"\x1b]52;c;\x07"), None);
        // Undecodable payloads are dropped, not forwarded as garbage.
        let mut s = Osc52Scanner::new();
        assert_eq!(s.feed(b"\x1b]52;c;=====\x07"), None);
    }

    #[test]
    fn osc52_scanner_ignores_other_sequences_and_recovers() {
        let mut s = Osc52Scanner::new();
        // Title OSC, a CSI, an OSC 5-something that is not 52, then a real
        // copy: only the copy comes out, and prior garbage doesn't wedge
        // the state machine.
        assert_eq!(
            s.feed(b"\x1b]0;title\x07\x1b[31m\x1b]521;x\x07\x1b]52;c;aGVsbG8=\x07"),
            Some("hello".to_string())
        );
        // The last complete write in a chunk wins (clipboard semantics).
        let mut s = Osc52Scanner::new();
        assert_eq!(
            s.feed(b"\x1b]52;c;aGVsbG8=\x07\x1b]52;c;aGk=\x07"),
            Some("hi".to_string())
        );
    }

    #[test]
    fn osc52_scanner_unwraps_tmux_passthrough_wrapped_writes() {
        // An agent that wraps its OSC 52 in tmux DCS passthrough doubles the
        // inner ESCs: `ESC P tmux; ESC ESC ] 52 ... ESC \`. The scanner must
        // still find the copy (BEL-terminated inner form, as emitted by our
        // own clipboard.rs and by OpenCode).
        let mut s = Osc52Scanner::new();
        assert_eq!(
            s.feed(b"\x1bPtmux;\x1b\x1b]52;c;aGVsbG8=\x07\x1b\\"),
            Some("hello".to_string())
        );
        // ST-terminated inner form: the terminator arrives ESC-doubled.
        let mut s = Osc52Scanner::new();
        assert_eq!(
            s.feed(b"\x1bPtmux;\x1b\x1b]52;c;aGVsbG8=\x1b\x1b\\\x1b\\"),
            Some("hello".to_string())
        );
    }

    #[test]
    fn osc52_observer_does_not_replay_stale_clipboard_writes() {
        let clipboard = Mutex::new(Some("old".to_string()));
        let sequence = AtomicU64::new(1);

        let mut existing = 0;
        let mut newly_connected = sequence.load(Ordering::Acquire);
        assert_eq!(
            osc52_clipboard_after(&clipboard, &sequence, &mut existing).as_deref(),
            Some("old")
        );
        assert_eq!(
            osc52_clipboard_after(&clipboard, &sequence, &mut newly_connected),
            None
        );

        *clipboard.lock().unwrap() = Some("new".to_string());
        sequence.fetch_add(1, Ordering::Release);
        assert_eq!(
            osc52_clipboard_after(&clipboard, &sequence, &mut existing).as_deref(),
            Some("new")
        );
        assert_eq!(
            osc52_clipboard_after(&clipboard, &sequence, &mut newly_connected).as_deref(),
            Some("new")
        );
    }

    #[test]
    fn reader_publishes_osc52_clipboard_from_pane_stream() {
        use std::io::Write;

        // Drive run_reader against a raw socket (posing as the pipe-pane
        // forwarder): an OSC 52 write in the pane stream must land in the
        // channel's clipboard slot (#2420), while the surrounding bytes
        // still reach the grid.
        let dir = tempfile::tempdir().expect("tempdir");
        let sock = dir.path().join("s.sock");
        let listener = UnixListener::bind(&sock).expect("bind");
        let parser = Arc::new(Mutex::new(vt100::Parser::new(24, 80, 0)));
        let stop = Arc::new(AtomicBool::new(false));
        let alive = Arc::new(AtomicBool::new(false));
        let clipboard: Arc<Mutex<Option<String>>> = Arc::new(Mutex::new(None));
        let ctx = ReaderCtx {
            parser: parser.clone(),
            stop: stop.clone(),
            seeded: Arc::new(AtomicBool::new(true)),
            stream: Arc::new(Mutex::new(None)),
            app_cursor: Arc::new(AtomicBool::new(false)),
            alive: alive.clone(),
            wakeup: Arc::new(Mutex::new(None)),
            clipboard: clipboard.clone(),
            chunk_seq: Arc::new(AtomicU64::new(0)),
            last_chunk_ms: Arc::new(AtomicU64::new(0)),
            prev_gap_ms: Arc::new(AtomicU64::new(u64::MAX)),
            sync_update_active: Arc::new(AtomicBool::new(false)),
            grid_gen: Arc::new(AtomicU64::new(0)),
            seed_epoch: Arc::new(AtomicU64::new(0)),
        };
        let reader = std::thread::spawn(move || run_reader(listener, ctx));
        let mut conn = UnixStream::connect(&sock).expect("connect");
        conn.write_all(b"visible\x1b]52;c;aGVsbG8=\x07")
            .expect("write pane output");

        let deadline = Instant::now() + Duration::from_secs(5);
        let copied = loop {
            if let Some(text) = clipboard.lock().unwrap().take() {
                break Some(text);
            }
            if Instant::now() >= deadline {
                break None;
            }
            std::thread::sleep(Duration::from_millis(5));
        };
        assert_eq!(copied.as_deref(), Some("hello"));
        assert!(
            parser
                .lock()
                .unwrap()
                .screen()
                .contents()
                .contains("visible"),
            "non-clipboard bytes must still reach the grid"
        );

        stop.store(true, Ordering::Relaxed);
        drop(conn);
        let _ = reader.join();
    }

    #[test]
    fn osc52_observer_publishes_copy_without_a_vt_grid() {
        use std::io::Write;

        // Terminal fallback renders capture-pane cells, not a vt100 grid. Its
        // raw observer must still extract a copy from pipe-pane's byte stream.
        let dir = tempfile::tempdir().expect("tempdir");
        let sock = dir.path().join("s.sock");
        let listener = UnixListener::bind(&sock).expect("bind");
        let stop = Arc::new(AtomicBool::new(false));
        let alive = Arc::new(AtomicBool::new(false));
        let clipboard = Arc::new(Mutex::new(None));
        let clipboard_seq = Arc::new(AtomicU64::new(0));
        let reader = {
            let stop = stop.clone();
            let alive = alive.clone();
            let clipboard = clipboard.clone();
            let clipboard_seq = clipboard_seq.clone();
            std::thread::spawn(move || {
                run_osc52_reader(listener, stop, alive, clipboard, clipboard_seq)
            })
        };
        let mut conn = UnixStream::connect(&sock).expect("connect");
        conn.write_all(b"\x1b]52;c;aGVsbG8=\x07")
            .expect("write pane output");

        let deadline = Instant::now() + Duration::from_secs(5);
        while clipboard_seq.load(Ordering::Acquire) == 0 {
            assert!(Instant::now() < deadline, "observer never received OSC 52");
            std::thread::sleep(Duration::from_millis(2));
        }
        let mut existing_viewer = 0;
        let mut newly_connected_viewer = clipboard_seq.load(Ordering::Acquire);
        assert_eq!(
            osc52_clipboard_after(&clipboard, &clipboard_seq, &mut existing_viewer).as_deref(),
            Some("hello")
        );
        assert_eq!(
            osc52_clipboard_after(&clipboard, &clipboard_seq, &mut newly_connected_viewer),
            None,
            "a new viewer must baseline rather than replay an old copy"
        );
        conn.write_all(b"\x1b]52;c;d29ybGQ=\x07")
            .expect("write second pane output");
        while clipboard_seq.load(Ordering::Acquire) < 2 {
            assert!(
                Instant::now() < deadline,
                "observer never received second OSC 52"
            );
            std::thread::sleep(Duration::from_millis(2));
        }
        assert_eq!(
            osc52_clipboard_after(&clipboard, &clipboard_seq, &mut existing_viewer).as_deref(),
            Some("world")
        );
        assert_eq!(
            osc52_clipboard_after(&clipboard, &clipboard_seq, &mut newly_connected_viewer)
                .as_deref(),
            Some("world"),
            "each viewer must observe the new copy independently"
        );
        assert!(alive.load(Ordering::Relaxed), "observer never became live");

        stop.store(true, Ordering::Relaxed);
        drop(conn);
        let _ = reader.join();
    }

    #[test]
    fn reader_chunk_timing_distinguishes_stream_from_lone_chunk() {
        use std::io::Write;

        // Drive run_reader against a raw socket (posing as the pipe-pane
        // forwarder), no tmux needed. The reader stamps each chunk's arrival;
        // `chunk_timing` feeds the capture worker's repaint-quiescence debounce,
        // which must tell a lone chunk (a keystroke echo, wide inter-chunk gap)
        // from a back-to-back stream (a multi-chunk repaint, small gap). Without
        // that distinction the worker samples half-repainted grids and the
        // paired terminal flashes (#2903).
        let dir = tempfile::tempdir().expect("tempdir");
        let sock = dir.path().join("s.sock");
        let listener = UnixListener::bind(&sock).expect("bind");
        let parser = Arc::new(Mutex::new(vt100::Parser::new(24, 80, 0)));
        let stop = Arc::new(AtomicBool::new(false));
        let chunk_seq = Arc::new(AtomicU64::new(0));
        let last_chunk_ms = Arc::new(AtomicU64::new(0));
        let prev_gap_ms = Arc::new(AtomicU64::new(u64::MAX));
        let ctx = ReaderCtx {
            parser,
            stop: stop.clone(),
            // Seeded upfront: this test has no capture-pane seed to wait for.
            seeded: Arc::new(AtomicBool::new(true)),
            stream: Arc::new(Mutex::new(None)),
            app_cursor: Arc::new(AtomicBool::new(false)),
            alive: Arc::new(AtomicBool::new(false)),
            wakeup: Arc::new(Mutex::new(None)),
            clipboard: Arc::new(Mutex::new(None)),
            chunk_seq: chunk_seq.clone(),
            last_chunk_ms: last_chunk_ms.clone(),
            prev_gap_ms: prev_gap_ms.clone(),
            sync_update_active: Arc::new(AtomicBool::new(false)),
            grid_gen: Arc::new(AtomicU64::new(0)),
            seed_epoch: Arc::new(AtomicU64::new(0)),
        };
        let reader = std::thread::spawn(move || run_reader(listener, ctx));
        let mut conn = UnixStream::connect(&sock).expect("connect");

        // Wait for the reader to finish processing the `n`th chunk. Writing the
        // next chunk only after the previous is consumed keeps them separate
        // reads (a unix stream is a byte stream, so two pending writes could
        // otherwise coalesce into one chunk).
        let wait_seq = |n: u64| {
            let deadline = Instant::now() + Duration::from_secs(5);
            while chunk_seq.load(Ordering::Relaxed) < n {
                assert!(
                    Instant::now() < deadline,
                    "reader did not process {n} chunks"
                );
                std::thread::sleep(Duration::from_millis(1));
            }
        };

        // First chunk (the repaint's clear): no prior chunk, so the gap is
        // "infinite" and it classifies as lone, never streaming.
        conn.write_all(b"\x1b[2J").expect("write clear");
        wait_seq(1);
        assert_eq!(
            prev_gap_ms.load(Ordering::Relaxed),
            u64::MAX,
            "the first chunk after arming is lone, not streaming"
        );

        // Two back-to-back reprint chunks: the reader records a real, small gap.
        conn.write_all(b"partial").expect("write partial");
        wait_seq(2);
        conn.write_all(b" repaint").expect("write rest");
        wait_seq(3);
        let stream_gap = prev_gap_ms.load(Ordering::Relaxed);
        assert!(
            stream_gap < 20,
            "back-to-back chunks record a small gap, got {stream_gap}"
        );

        // A chunk after a quiet pause records a much wider gap, so it reads as a
        // lone chunk and samples immediately rather than debouncing.
        std::thread::sleep(Duration::from_millis(40));
        conn.write_all(b"!").expect("write lone");
        wait_seq(4);
        let quiet_gap = prev_gap_ms.load(Ordering::Relaxed);
        assert!(
            quiet_gap >= 20 && quiet_gap > stream_gap,
            "a chunk after a 40ms pause is lone (gap {quiet_gap}) vs streamed (gap {stream_gap})"
        );

        stop.store(true, Ordering::Relaxed);
        drop(conn);
        let _ = reader.join();
    }

    #[test]
    fn grid_content_assembles_scrollback_and_screen() {
        // 4-row screen; 12 distinct lines means several rows scroll into
        // history. Markers are non-substrings of each other (LINE01 vs LINE12).
        let mut p = vt100::Parser::new(4, 20, 100);
        for i in 1..=12 {
            p.process(format!("LINE{i:02}\r\n").as_bytes());
        }

        // A wide window returns history + screen, history_size > 0.
        let (content, history) = grid_content(&mut p, 100, 20, 4);
        assert!(history > 0, "expected scrollback depth, got {history}");
        assert!(
            content.contains("LINE01"),
            "missing oldest line:\n{content}"
        );
        assert!(
            content.contains("LINE12"),
            "missing newest line:\n{content}"
        );

        // A screen-sized window returns only the live screen (no old history),
        // and the offset is restored to the live edge afterward.
        let (screen_only, _) = grid_content(&mut p, 4, 20, 4);
        assert!(
            !screen_only.contains("LINE01"),
            "screen-only window should not include scrollback:\n{screen_only}"
        );
        assert_eq!(p.screen().scrollback(), 0, "live-edge offset not restored");
    }

    #[test]
    fn reader_drops_pre_seed_bytes_but_still_taps_clipboard() {
        use std::io::Write;

        // `arm` orders the pipe first and the seed second, so every byte the
        // pane emits while the channel is arming is already folded into the
        // `capture-pane` the seed is built from. Replaying those bytes once
        // `seeded` flipped applied them TWICE: the output appeared duplicated
        // lower down, carrying a second copy of zsh's PROMPT_EOL_MARK onto a
        // row tmux has none on, and shifting every later row. A shell pane only
        // appends, so it never washed out. They must be dropped instead.
        //
        // The OSC 52 tap is deliberately NOT gated on the seed: a copy that
        // lands while arming has no other route to the host clipboard, and it
        // doubles here as the barrier proving the pre-seed chunk was consumed
        // (a dropped chunk bumps neither `grid_gen` nor the chunk counters).
        let dir = tempfile::tempdir().expect("tempdir");
        let sock = dir.path().join("s.sock");
        let listener = UnixListener::bind(&sock).expect("bind");
        let stop = Arc::new(AtomicBool::new(false));
        let grid_gen = Arc::new(AtomicU64::new(0));
        let seeded = Arc::new(AtomicBool::new(false));
        let parser = Arc::new(Mutex::new(vt100::Parser::new(6, 40, 0)));
        let clipboard: Arc<Mutex<Option<String>>> = Arc::new(Mutex::new(None));
        let ctx = ReaderCtx {
            parser: parser.clone(),
            stop: stop.clone(),
            seeded: seeded.clone(),
            stream: Arc::new(Mutex::new(None)),
            app_cursor: Arc::new(AtomicBool::new(false)),
            alive: Arc::new(AtomicBool::new(false)),
            wakeup: Arc::new(Mutex::new(None)),
            clipboard: clipboard.clone(),
            chunk_seq: Arc::new(AtomicU64::new(0)),
            last_chunk_ms: Arc::new(AtomicU64::new(0)),
            prev_gap_ms: Arc::new(AtomicU64::new(u64::MAX)),
            sync_update_active: Arc::new(AtomicBool::new(false)),
            grid_gen: grid_gen.clone(),
            seed_epoch: Arc::new(AtomicU64::new(0)),
        };
        let reader = std::thread::spawn(move || run_reader(listener, ctx));
        let mut conn = UnixStream::connect(&sock).expect("connect");

        // Pre-seed: pane output plus an OSC 52 copy, all while `seeded == false`.
        conn.write_all(b"PRE-SEED-OUTPUT\x1b]52;c;aGVsbG8=\x07")
            .expect("write pre-seed");
        let deadline = Instant::now() + Duration::from_secs(5);
        while clipboard.lock().unwrap().is_none() {
            assert!(
                Instant::now() < deadline,
                "reader never tapped the pre-seed OSC 52"
            );
            std::thread::sleep(Duration::from_millis(2));
        }
        assert_eq!(
            clipboard.lock().unwrap().as_deref(),
            Some("hello"),
            "clipboard must still be tapped while arming"
        );
        assert_eq!(
            grid_gen.load(Ordering::Relaxed),
            0,
            "a dropped pre-seed chunk must not bump the grid generation"
        );

        // The seed lands, then post-seed output arrives.
        seeded.store(true, Ordering::Relaxed);
        conn.write_all(b"POST-SEED-OUTPUT")
            .expect("write post-seed");
        let deadline = Instant::now() + Duration::from_secs(5);
        while grid_gen.load(Ordering::Relaxed) < 1 {
            assert!(Instant::now() < deadline, "post-seed chunk never applied");
            std::thread::sleep(Duration::from_millis(2));
        }

        let screen = {
            let p = parser.lock().unwrap();
            let s = p.screen();
            (0..6)
                .map(|r| {
                    (0..40)
                        .map(|c| match s.cell(r, c) {
                            Some(cell) if cell.has_contents() => cell.contents(),
                            _ => " ",
                        })
                        .collect::<String>()
                })
                .collect::<Vec<_>>()
                .join("\n")
        };
        assert!(
            !screen.contains("PRE-SEED"),
            "pre-seed bytes were replayed into the grid (double-applied):\n{screen}"
        );
        assert!(
            screen.contains("POST-SEED-OUTPUT"),
            "post-seed bytes must still reach the grid:\n{screen}"
        );

        stop.store(true, Ordering::Relaxed);
        drop(conn);
        let _ = reader.join();
    }

    #[test]
    fn reconcile_step_resizes_and_confirms_drift_before_reseeding() {
        // (tmux, grid, pending, grid_gen) -> decision
        let cases = [
            // Geometry and cursor agree: nothing to do, any armed drift clears.
            (
                (80, 24, 5, 3),
                (80, 24, 5, 3),
                None,
                7,
                GridReconcile::InSync,
            ),
            (
                (80, 24, 5, 3),
                (80, 24, 5, 3),
                Some(7),
                7,
                GridReconcile::InSync,
            ),
            // Geometry wins over a cursor mismatch: the reflow moves it anyway.
            (
                (80, 30, 5, 3),
                (80, 24, 9, 9),
                None,
                7,
                GridReconcile::Resize,
            ),
            (
                (81, 24, 5, 3),
                (80, 24, 5, 3),
                Some(7),
                7,
                GridReconcile::Resize,
            ),
            // First sighting of a cursor mismatch only arms; a probe that raced
            // the byte stream must not cost a reseed.
            (
                (80, 24, 5, 3),
                (80, 24, 4, 3),
                None,
                7,
                GridReconcile::ArmDrift,
            ),
            // Still mismatched but the grid took output in between, so the
            // earlier probe was a race, not drift. Re-arm at the new generation.
            (
                (80, 24, 5, 3),
                (80, 24, 4, 3),
                Some(7),
                8,
                GridReconcile::ArmDrift,
            ),
            // Same mismatch, generation unchanged: no output could explain it.
            (
                (80, 24, 5, 3),
                (80, 24, 4, 3),
                Some(7),
                7,
                GridReconcile::Reseed,
            ),
            // Row drift alone is enough (the doubled-output case shifts rows,
            // not columns).
            (
                (80, 24, 5, 6),
                (80, 24, 5, 3),
                Some(0),
                0,
                GridReconcile::Reseed,
            ),
            // A pane parked at a pending wrap: tmux reports `cursor_x ==
            // pane_width` (verified against tmux 3.6) while the seeded grid is
            // clamped to `pane_width - 1` by vt100's CUP. Reading that as drift
            // reseeds every other pass forever, since the reseed reproduces the
            // same clamped column.
            (
                (10, 5, 10, 0),
                (10, 5, 9, 0),
                None,
                7,
                GridReconcile::InSync,
            ),
            (
                (10, 5, 10, 0),
                (10, 5, 9, 0),
                Some(7),
                7,
                GridReconcile::InSync,
            ),
            // The clamp is per-pane-width, not a blanket "ignore column 9".
            (
                (80, 24, 10, 0),
                (80, 24, 9, 0),
                Some(7),
                7,
                GridReconcile::Reseed,
            ),
        ];
        for (tmux, grid, pending, gen, want) in cases {
            assert_eq!(
                reconcile_step(tmux, grid, pending, gen),
                want,
                "tmux={tmux:?} grid={grid:?} pending={pending:?} gen={gen}"
            );
        }
    }

    #[test]
    fn parse_size_cursor_rejects_short_or_non_numeric_probes() {
        // A partial parse would hand `reconcile_step` a bogus cursor, which reads
        // as drift and reseeds the grid every pass. Short and unparseable lines
        // must come back None so the reconcile pass simply skips.
        let cases = [
            ("80 24 5 3", Some((80u16, 24u16, 5u16, 3u16))),
            // tmux pads with a trailing newline.
            ("80 24 5 3\n", Some((80, 24, 5, 3))),
            // Extra trailing fields are ignored, not an error.
            ("80 24 5 3 99", Some((80, 24, 5, 3))),
            // A pane that vanished mid-probe: fewer fields than asked for.
            ("80 24 5", None),
            ("80 24", None),
            ("", None),
            // A format tmux could not resolve comes back non-numeric.
            ("80 24 5 #{cursor_y}", None),
            // Negative / overflowing values are not u16.
            ("80 24 -1 3", None),
            ("80 24 5 99999", None),
        ];
        for (raw, want) in cases {
            assert_eq!(parse_size_cursor(raw), want, "{raw:?}");
        }
    }

    #[test]
    fn cbt_target_col_matches_tmux_tab_stops() {
        let cases = [
            // (col, cols, count, expected)
            (0, 40, 1, 0),
            (8, 40, 1, 0),
            (9, 40, 1, 8),
            (24, 40, 1, 16),
            (24, 40, 2, 8),
            (30, 40, 1, 24),
            (30, 40, 2, 16),
            (39, 40, 2, 24),
            // Pending wrap on 40-col and 41-col panes clamps to cols - 1 first.
            (40, 40, 1, 32),
            (40, 40, 2, 24),
            (41, 41, 1, 32),
            // Exact Antigravity mid-typing CBT: col 58 -> 56 -> 48.
            (58, 120, 2, 48),
            // Count 0 defaults to 1.
            (30, 40, 0, 24),
            // Overshoot saturates at column 0.
            (30, 40, 99, 0),
        ];
        for (col, cols, count, expected) in cases {
            assert_eq!(
                cbt_target_col(col, cols, count),
                expected,
                "col={col} cols={cols} count={count}"
            );
        }
    }

    #[test]
    fn normalizer_handles_antigravity_cbt_mid_typing_and_split_reads() {
        // Exact sequence captured from Antigravity CLI 1.5.19 when inserting
        // characters in the middle of a prompt: after writing "Eravity cli"
        // (ending at col 58), agy optimizes CUB 10 into CBT 2 (`\x1b[2Z`)
        // because 48 is a multiple of 8. Without CBT support, vt100 drops
        // `\x1b[2Z` and paints "Rravity cli" 10 columns too far right.
        let prefix = "> hello world this is a typing test in antigINSravity cli";
        let stream = concat!(
            "\x1b[?2026hEravity cli\x1b[2Z\x1b[?2026l",
            "\x1b[?2026hRravity cli\x1b[10D\x1b[?2026l",
        )
        .as_bytes();

        for chunk_size in [stream.len(), 7, 1] {
            let mut p = vt100::Parser::new(4, 120, 0);
            let mut norm = VtSequenceNormalizer::default();
            norm.process(&mut p, prefix.as_bytes());
            // Move cursor to col 47 (the 'r' of "ravity cli").
            norm.process(&mut p, b"\x1b[10D");
            for chunk in stream.chunks(chunk_size) {
                norm.process(&mut p, chunk);
            }
            let row0 = p.screen().rows(0, 120).next().unwrap_or_default();
            assert_eq!(
                row0, "> hello world this is a typing test in antigINSERravity cli",
                "chunk_size={chunk_size}"
            );
            assert_eq!(
                p.screen().cursor_position(),
                (0, 49),
                "chunk_size={chunk_size}"
            );
        }
    }

    #[test]
    fn normalizer_translates_rep_hpa_hvp_scosc_ind_nel_and_preserves_decslrm() {
        let mut p = vt100::Parser::new(6, 40, 0);
        let mut norm = VtSequenceNormalizer::default();

        // REP (`CSI Ps b`) repeats last graphic char, ignoring OSC titles and
        // private CSI parameters in between.
        norm.process(&mut p, b"A\x1b]2;title\x07\x1b[?2026h\x1b[3b\x1b[?2026l");
        assert_eq!(p.screen().rows(0, 40).next().unwrap_or_default(), "AAAA");
        assert_eq!(p.screen().cursor_position(), (0, 4));

        // HPA (`CSI Ps \``), HVP (`CSI r;c f`), SCOSC/SCORC (`CSI s`/`u`).
        norm.process(&mut p, b"\x1b[10`X");
        assert_eq!(p.screen().cursor_position(), (0, 10));
        norm.process(&mut p, b"\x1b[2;6f\x1b[s\x1b[1;1H\x1b[uY");
        assert_eq!(p.screen().cursor_position(), (1, 6));
        assert_eq!(p.screen().cell(1, 5).map(|c| c.contents()), Some("Y"));

        // DECSLRM (`CSI 2;10 s`, non-empty params) must not trigger SCOSC.
        norm.process(&mut p, b"\x1b[4;3H\x1b[2;10s\x1b[1;1H\x1b[u");
        assert_eq!(p.screen().cursor_position(), (1, 5));

        // IND (`ESC D`) moves down preserving column; NEL (`ESC E`) moves to col 0.
        norm.process(&mut p, b"\x1b[1;5H\x1bD");
        assert_eq!(p.screen().cursor_position(), (1, 4));
        norm.process(&mut p, b"\x1bE");
        assert_eq!(p.screen().cursor_position(), (2, 0));
    }

    #[test]
    fn seeded_cursor_row_bottom_anchors_when_capture_height_differs() {
        let cases = [
            // Matching heights or unknown pane_height: direct clamp.
            (5, 24, 24, 5),
            (30, 24, 24, 23),
            (5, 0, 24, 5),
            // Capture taller (40 rows) poured into shorter grid (30 rows):
            // row 38 (1 row above bottom) maps to row 28 (1 row above bottom).
            (38, 40, 30, 28),
            // Row scrolled off the top of the shorter grid clamps to row 0.
            (5, 40, 30, 0),
        ];
        for (cy, pane_h, grid_rows, expected) in cases {
            assert_eq!(
                seeded_cursor_row(cy, pane_h, grid_rows),
                expected,
                "cy={cy} pane_h={pane_h} grid_rows={grid_rows}"
            );
        }
    }

    #[test]
    fn swap_seeded_parser_stands_down_on_raced_generation_or_unread_pipe() {
        use std::io::Write;

        let parser = Mutex::new(vt100::Parser::new(6, 40, 0));
        let app_cursor = AtomicBool::new(false);
        let grid_gen = AtomicU64::new(5);
        let seed_epoch = AtomicU64::new(0);
        parser.lock().unwrap().process(b"live-state");

        let seed = assemble_seed_stream(b"snapshot\n", &PaneSeedState::default(), 6);

        // Generation moved since capture started -> stand down.
        assert!(!swap_seeded_parser(
            &parser,
            &app_cursor,
            &grid_gen,
            &seed_epoch,
            Some(4),
            None,
            &seed,
            40,
            6,
        ));
        assert!(parser
            .lock()
            .unwrap()
            .screen()
            .contents()
            .contains("live-state"));

        // Unread bytes waiting in the pipe socket -> stand down (#3759).
        let (rx, mut tx) = UnixStream::pair().expect("socketpair");
        tx.write_all(b"pending-keystroke").expect("write");
        assert!(!swap_seeded_parser(
            &parser,
            &app_cursor,
            &grid_gen,
            &seed_epoch,
            Some(5),
            Some(&rx),
            &seed,
            40,
            6,
        ));
        assert!(parser
            .lock()
            .unwrap()
            .screen()
            .contents()
            .contains("live-state"));

        // Drain the socket -> guarded swap now succeeds and bumps seed_epoch.
        let mut drain = [0u8; 32];
        let _ = (&rx).read(&mut drain).expect("drain");
        assert!(swap_seeded_parser(
            &parser,
            &app_cursor,
            &grid_gen,
            &seed_epoch,
            Some(5),
            Some(&rx),
            &seed,
            40,
            6,
        ));
        assert!(parser
            .lock()
            .unwrap()
            .screen()
            .contents()
            .contains("snapshot"));
        assert_eq!(grid_gen.load(Ordering::Relaxed), 6);
        assert_eq!(seed_epoch.load(Ordering::Relaxed), 1);
    }

    #[test]
    fn rows_one_vt_channel_wraps_without_panicking() {
        let name = format!("aoe_test_vt_row1_{}", std::process::id());
        let dir = tempfile::tempdir().expect("tempdir");
        let (ch, alive) = dummy_channel(&name, dir.path());
        alive.store(true, Ordering::Relaxed);

        // Resizing to rows=1 must clamp the internal vt100::Parser to >= 2 rows
        // so wrapping output never trips vt100 0.16's 1-row underflow panic.
        ch.apply_known_resize(10, 1);
        assert_eq!(ch.tmux_state().rows.load(Ordering::Relaxed), 1);
        ch.tmux_state()
            .parser
            .lock()
            .unwrap()
            .process(b"0123456789abcdefghij0123456789");
        ch.tmux_state().grid_gen.fetch_add(1, Ordering::Relaxed);

        let (sampled, cursor) = ch.sample(4).expect("sample on 1-row pane");
        assert!(cursor.is_some());
        assert!(!sampled.is_empty());

        let (padded, _) = ch
            .sample_rows_padded(10, 1)
            .expect("sample_rows_padded on 1-row pane");
        assert_eq!(padded.len(), 1);

        // `swap_seeded_parser` with rows=1 must also stay safe on wrapping streams.
        assert!(swap_seeded_parser(
            &ch.tmux_state().parser,
            &ch.tmux_state().app_cursor,
            &ch.tmux_state().grid_gen,
            &ch.tmux_state().seed_epoch,
            None,
            None,
            b"wrapping line much wider than ten columns!!",
            10,
            1,
        ));
    }

    #[test]
    fn sync_update_scanner_handles_multi_param_dec_private_csi() {
        let mut scanner = SyncUpdateScanner::default();

        // Combined begin `CSI ? 25 ; 2026 h` activates synchronized update.
        let begin = scanner.feed(b"before\x1b[?25;2026hmid");
        assert!(!begin.was_active);
        assert!(begin.is_active);
        assert!(!begin.completed_frame);

        // Combined end `CSI ? 25 ; 2026 l` split across reads closes it cleanly.
        let part1 = scanner.feed(b"\x1b[?25;");
        assert!(part1.was_active);
        assert!(part1.is_active);
        assert!(!part1.completed_frame);

        let part2 = scanner.feed(b"2026lafter");
        assert!(part2.was_active);
        assert!(!part2.is_active);
        assert!(part2.completed_frame);

        // `2026` as the first parameter followed by another mode (`CSI ? 2026 ; 25 h/l`).
        let begin2 = scanner.feed(b"\x1b[?2026;25h");
        assert!(begin2.is_active);
        let end2 = scanner.feed(b"\x1b[?2026;25l");
        assert!(!end2.is_active);
        assert!(end2.completed_frame);

        // Unrelated DEC private mode `CSI ? 25 l` must not toggle sync update.
        let begin3 = scanner.feed(b"\x1b[?2026h");
        assert!(begin3.is_active);
        let unrelated = scanner.feed(b"\x1b[?25l");
        assert!(unrelated.is_active);
        assert!(!unrelated.completed_frame);
    }

    #[test]
    fn osc52_scanner_releases_payload_buffer_on_abort_and_fast_paths_plain_chunks() {
        let mut scanner = Osc52Scanner::new();
        assert_eq!(scanner.feed(b"plain output with no escapes"), None);
        assert_eq!(scanner.payload.capacity(), 0);

        // Start a valid-looking OSC 52 payload, then abort with an illegal byte.
        let mut bad = b"\x1b]52;c;".to_vec();
        bad.extend(std::iter::repeat_n(b'A', 4096));
        bad.push(b'!'); // invalid base64 byte -> abort
        assert_eq!(scanner.feed(&bad), None);
        assert_eq!(
            scanner.payload.capacity(),
            0,
            "aborted OSC 52 sequence must drop its payload allocation"
        );
    }

    #[test]
    fn vt_channel_chunk_timing_reports_recent_elapsed_on_first_chunk() {
        let name = format!("aoe_test_vt_timing_{}", std::process::id());
        let dir = tempfile::tempdir().expect("tempdir");
        let (ch, _alive) = dummy_channel(&name, dir.path());
        assert!(ch.chunk_timing().is_none());

        let state = ch.tmux_state();
        let now = chunk_now_ms();
        state.last_chunk_ms.store(now, Ordering::Relaxed);
        state.prev_gap_ms.store(u64::MAX, Ordering::Relaxed);
        state.chunk_seq.store(1, Ordering::Release);

        let (since, prev_gap) = ch.chunk_timing().expect("timing available after chunk 1");
        assert!(since < 5_000, "unexpected first-chunk elapsed: {since}");
        assert_eq!(prev_gap, u64::MAX);
    }
}
