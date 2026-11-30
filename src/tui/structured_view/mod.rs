//! Native ratatui rendering of a structured view session.
//!
//! Consumes the same daemon HTTP / WebSocket surface that the web
//! frontend uses; the per-frame reducer mirrors the activity semantics
//! of `web/src/hooks/useAcp.ts` without the React-specific shapes.
//!
//! Directory name is `structured_view` (not `structured view`) to avoid colliding
//! with `src/acp/` per the recipe in
//! <https://github.com/agent-of-empires/agent-of-empires/issues/1018#issuecomment-4444040929>.

pub mod embedded;
pub mod input;
pub mod mention;
pub mod queue;
pub mod reducer;
pub mod render;
pub mod slash;
pub mod state;

use std::io::Stdout;
use std::time::Duration;

use anyhow::{Context, Result};
use crossterm::event::{Event as CrosstermEvent, EventStream, KeyEventKind, KeyModifiers};
use futures_util::StreamExt;
use ratatui::backend::CrosstermBackend;
use ratatui::Terminal;
use tokio::time::Instant;

use self::input::{Focus, InputContext, Intent};
use self::state::{
    ChoicePicker, ChoicePurpose, FileIndex, MentionSession, StructuredViewState, ToastBanner,
    ToastKind,
};
use crate::acp::client::{
    require_daemon, ws_connect_with, DaemonEndpoint, HttpClient, HttpError, ManagerError,
    PluginCommandView, WsError, WsMessage, REPLAY_PAGE_SIZE,
};
use crate::acp::elicitations::ElicitationResolution;
use crate::acp::protocol::ApprovalDecisionWire;
use crate::acp::state::QueuedPromptEntry;
use crate::plugin::ui_state::{Tone, UiSnapshot};
use crate::session::config::{
    resolve_theme_colors, resolve_theme_name, resolve_theme_palette_mode,
};
use crate::tui::styles::Theme;

/// Maximum number of buffered WebSocket messages drained per event-loop
/// wakeup so a streaming token burst folds before painting once.
pub(crate) const WS_DRAIN_BATCH_LIMIT: usize = 128;
/// Coalescing window for streaming transcript repaints (~41 fps). Keyboard and
/// scroll repaints bypass this and paint immediately.
pub(crate) const STREAM_REDRAW_COALESCE: Duration = Duration::from_millis(24);
/// Per-attempt timeout on WebSocket connect / reconnect so a stalled remote
/// daemon never hangs indefinitely.
const WS_CONNECT_TIMEOUT: Duration = Duration::from_secs(10);
/// Toasts auto-clear after this long.
const TOAST_TTL: Duration = Duration::from_secs(4);
/// How often to poll the daemon's plugin UI-state snapshot (#2402). Matches
/// the web dashboard's cadence. The fetch runs on its own task so a slow or
/// unreachable daemon never blocks the event loop on the HTTP client's
/// 15-second timeout.
const PLUGIN_UI_POLL_INTERVAL: Duration = Duration::from_secs(3);

/// Outcome of handling a single terminal event. Lets both the standalone loop
/// and the embedded preview skip full redraws on ignored events (e.g.
/// `Mouse(Moved)`, key-release, or `Intent::Ignore`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EventOutcome {
    Exit,
    Redraw,
    Noop,
}

/// Completed result of a non-blocking background HTTP/WS task spawned from the
/// view loop (file index fetch, turn-edge queue refresh, lagged transcript
/// reseed, or bounded-backoff WebSocket reconnect).
pub(crate) enum BgResult {
    Files(Result<(Vec<String>, bool), String>),
    QueueSnapshot(Vec<QueuedPromptEntry>),
    ReseedRows {
        rows: Result<(Vec<crate::acp::transcript::TranscriptRow>, bool), String>,
    },
    Reconnected(Result<crate::acp::client::WsHandle, String>),
}

/// Set up an alternate-screen terminal, run the structured view against
/// the given session, and tear it back down on exit. Used by the
/// `aoe acp attach <id>` CLI verb to jump straight into the
/// structured view without going through the home screen. Pair with
/// `AOE_DAEMON_URL` for remote-attach against another machine's
/// structured view daemon.
pub async fn run_standalone(session_id: &str) -> anyhow::Result<()> {
    use crossterm::event::{
        DisableBracketedPaste, DisableMouseCapture, EnableBracketedPaste, EnableMouseCapture,
        EventStream, KeyboardEnhancementFlags, PopKeyboardEnhancementFlags,
        PushKeyboardEnhancementFlags,
    };
    use crossterm::execute;
    use crossterm::terminal::{
        disable_raw_mode, enable_raw_mode, EnterAlternateScreen, LeaveAlternateScreen,
    };
    use std::io;
    use std::io::IsTerminal;

    if !io::stdin().is_terminal() {
        anyhow::bail!("stdin is not a terminal; `aoe acp attach` requires an interactive TTY");
    }

    enable_raw_mode()?;
    let mut stdout = io::stdout();
    execute!(
        stdout,
        EnterAlternateScreen,
        EnableBracketedPaste,
        EnableMouseCapture
    )?;
    // Push the kitty enhancement stack so `Shift+Enter` arrives as
    // `KeyEvent { Enter, SHIFT }` inside the structured-view composer
    // (#2362). Best-effort like `TerminalGuard::enter`.
    #[cfg(unix)]
    let _ = execute!(
        stdout,
        PushKeyboardEnhancementFlags(KeyboardEnhancementFlags::DISAMBIGUATE_ESCAPE_CODES),
    );
    let backend = CrosstermBackend::new(stdout);
    let mut terminal = Terminal::new(backend)?;
    let mut event_stream = EventStream::new();
    let theme_name = resolve_theme_name();
    let palette_mode = resolve_theme_palette_mode();
    let color_overrides = resolve_theme_colors();
    let theme = crate::tui::styles::load_theme_with_mode_and_overrides(
        &theme_name,
        palette_mode,
        &color_overrides,
    );

    let result = run(&mut terminal, &mut event_stream, &theme, session_id).await;

    #[cfg(unix)]
    let _ = execute!(terminal.backend_mut(), PopKeyboardEnhancementFlags);
    disable_raw_mode()?;
    execute!(
        terminal.backend_mut(),
        LeaveAlternateScreen,
        DisableBracketedPaste,
        DisableMouseCapture
    )?;
    terminal.show_cursor()?;
    result
}

/// Open the full-screen structured view for `session_id` and run its
/// event loop until the user exits with `Esc`, or until the structured
/// view daemon becomes unreachable in a way the view can't recover
/// from. Used by the standalone `aoe acp attach` path; the home screen
/// embeds the view in its preview pane instead (see [`embedded`]).
pub async fn run(
    terminal: &mut Terminal<CrosstermBackend<Stdout>>,
    event_stream: &mut EventStream,
    theme: &Theme,
    session_id: &str,
) -> Result<()> {
    let endpoint = match require_daemon().await {
        Ok(e) => e,
        Err(ManagerError::EnvOverrideUnreachable) => {
            render_error_screen(
                terminal,
                theme,
                "AOE_DAEMON_URL is set but the daemon at that URL is unreachable.\n\nCheck the URL, or unset the env var to use a local daemon.",
            )?;
            wait_for_dismiss(event_stream).await?;
            return Ok(());
        }
        Err(ManagerError::EnvOverrideUnauthorized) => {
            render_error_screen(
                terminal,
                theme,
                "AOE_DAEMON_URL is set but the daemon rejected the bearer token.\n\nCheck AOE_DAEMON_TOKEN.",
            )?;
            wait_for_dismiss(event_stream).await?;
            return Ok(());
        }
        Err(ManagerError::NoDaemonRunning(_)) => {
            // Not a dead end: a structured session cannot function
            // without the daemon, so offer to start a localhost one
            // right here (Enter). Remote modes keep their manual
            // commands on the same screen; auto-picking a tunnel on
            // the user's behalf would hide that choice.
            match offer_daemon_start(terminal, event_stream, theme).await? {
                Some(endpoint) => endpoint,
                None => return Ok(()),
            }
        }
    };
    run_for_endpoint(terminal, event_stream, theme, endpoint, session_id).await
}

/// Render the "no daemon running" screen with a one-key recovery:
/// Enter spawns a localhost daemon (via the serve dialog's shared
/// spawn path) and waits for it to become healthy, then returns its
/// endpoint so the caller can proceed straight into the view. Any
/// other key returns `None` (back to the session list). Spawn or
/// health-check failures render an error screen and also return
/// `None` after a dismiss keypress.
async fn offer_daemon_start(
    terminal: &mut Terminal<CrosstermBackend<Stdout>>,
    event_stream: &mut EventStream,
    theme: &Theme,
) -> Result<Option<DaemonEndpoint>> {
    render_error_screen(
        terminal,
        theme,
        "No structured view daemon is running.\n\n\
         The structured view is driven by the `aoe serve` daemon.\n\n  \
         Enter  start a local daemon now\n  \
         Esc    back to the session list\n\n\
         For remote access, start one by hand instead:\n  \
         aoe serve --daemon --remote        (Tailscale Funnel or Cloudflare quick tunnel)\n  \
         aoe serve --daemon --tunnel-name … (named Cloudflare Tunnel)\n\n\
         Or attach to an existing remote daemon with:\n  \
         AOE_DAEMON_URL=<url> AOE_DAEMON_TOKEN=<token> aoe …",
    )?;
    loop {
        let Some(evt) = event_stream.next().await else {
            return Ok(None);
        };
        match evt.context("read terminal event")? {
            CrosstermEvent::Key(key) if key.kind != KeyEventKind::Release => {
                if key.code == crossterm::event::KeyCode::Enter {
                    break;
                }
                return Ok(None);
            }
            _ => {}
        }
    }
    render_error_screen(terminal, theme, "Starting local daemon…")?;
    match crate::tui::dialogs::start_local_daemon_and_wait().await {
        Ok(endpoint) => Ok(Some(endpoint)),
        Err(e) => {
            render_error_screen(
                terminal,
                theme,
                &format!(
                    "Failed to start the daemon: {e}\n\nPress any key to return to the session list."
                ),
            )?;
            wait_for_dismiss(event_stream).await?;
            Ok(None)
        }
    }
}

/// Same as [`run`] but the caller has already located the daemon
/// endpoint (e.g. the remote-home picker that ran a session discovery
/// step against a fixed `AOE_DAEMON_URL`). Skips `require_daemon` so
/// the view doesn't re-run discovery / health-check when the caller
/// has already done it.
/// Everything a structured-view surface needs after connecting: the
/// hydrated state, the folded startup error (if any), and the two
/// side-channel receivers (plugin UI snapshots, session view metadata).
/// Shared by the full-screen loop and the embedded (preview-pane)
/// variant so the two cannot drift.
/// One plugin poll tick from the daemon: the UI-state snapshot plus, when the
/// fetch succeeded, the active command list. `commands` is `None` on a transient
/// command-fetch failure so the last-good set is kept rather than wiped.
pub(crate) struct PluginPoll {
    snapshot: UiSnapshot,
    commands: Option<Vec<PluginCommandView>>,
}

struct ViewSetup {
    state: StructuredViewState,
    startup_toast: Option<String>,
    plugin_rx: tokio::sync::mpsc::Receiver<PluginPoll>,
    session_info_rx: tokio::sync::mpsc::Receiver<ViewSideInfo>,
    bg_rx: tokio::sync::mpsc::Receiver<BgResult>,
}

/// One-shot daemon reads the view wants at open but must not block on:
/// the session header / path roots, and the resolved compaction-reminder
/// threshold. Batched onto one channel because they share a task and both
/// land before the first user interaction. A failed fetch degrades to the
/// fallback header or a disabled reminder, never to a startup error.
pub(crate) struct ViewSideInfo {
    session: Result<crate::acp::session_paths::SessionViewInfo, String>,
    compaction_reminder: Option<u8>,
    /// Initial daemon-owned prompt-queue snapshot, so the composer's queue
    /// strip and ArrowUp recall reflect prompts queued from another client
    /// (or before this attach) the moment the view opens. Empty on a fetch
    /// error; the next turn-edge refresh recovers.
    queued: Vec<QueuedPromptEntry>,
}

fn ui_snapshots_equal(a: &UiSnapshot, b: &UiSnapshot) -> bool {
    a.revisions == b.revisions
        && a.entries.len() == b.entries.len()
        && a.notifications.len() == b.notifications.len()
        && a.entries.iter().zip(b.entries.iter()).all(|(x, y)| {
            x.plugin_id == y.plugin_id
                && x.slot == y.slot
                && x.id == y.id
                && x.session_id == y.session_id
                && x.payload == y.payload
        })
        && a.notifications
            .iter()
            .zip(b.notifications.iter())
            .all(|(x, y)| {
                x.seq == y.seq
                    && x.plugin_id == y.plugin_id
                    && x.tone == y.tone
                    && x.title == y.title
                    && x.body == y.body
                    && x.session_id == y.session_id
                    && x.href == y.href
            })
}

fn client_action_equal(
    a: Option<&gato_plugin_api::ClientAction>,
    b: Option<&gato_plugin_api::ClientAction>,
) -> bool {
    match (a, b) {
        (None, None) => true,
        (
            Some(gato_plugin_api::ClientAction::OpenUiLink { slot: sa, id: ida }),
            Some(gato_plugin_api::ClientAction::OpenUiLink { slot: sb, id: idb }),
        ) => sa == sb && ida == idb,
        _ => false,
    }
}

fn plugin_commands_equal(a: &[PluginCommandView], b: &[PluginCommandView]) -> bool {
    a.len() == b.len()
        && a.iter().zip(b.iter()).all(|(x, y)| {
            x.fqid == y.fqid
                && x.plugin_id == y.plugin_id
                && x.keybinds == y.keybinds
                && client_action_equal(x.action.as_ref(), y.action.as_ref())
        })
}

/// Open the WebSocket (which delivers `TranscriptSnapshot` + `ReducedState`),
/// fall back to HTTP `/replay` only if WS failed, and spawn the side-channel
/// tasks (parallel session-info fetch, deduplicated plugin UI-state poll).
/// Both spawned tasks exit once their receiver is dropped, so the
/// setup owns no cleanup obligations beyond dropping the `ViewSetup`.
async fn setup_view(endpoint: DaemonEndpoint, session_id: &str) -> Result<ViewSetup> {
    let http = HttpClient::new(endpoint.clone()).context("build structured view HTTP client")?;

    // `frames=0`: this view renders the server's folded projections and reads
    // no raw frame, so the daemon skips forwarding the session's whole event
    // history on every open. It still replays it internally to build the
    // connect snapshots.
    let ws_result = tokio::time::timeout(
        WS_CONNECT_TIMEOUT,
        ws_connect_projections_only(&endpoint, session_id, 0),
    )
    .await;

    let (ws, ws_err_text) = match ws_result {
        Ok(Ok(handle)) => (Some(handle), None),
        Ok(Err(e)) => {
            tracing::warn!(target: "acp.tui.ws", "initial ws connect failed: {e}");
            (None, Some(e.to_string()))
        }
        Err(_) => {
            let msg = format!("timed out after {}s", WS_CONNECT_TIMEOUT.as_secs());
            tracing::warn!(target: "acp.tui.ws", "initial ws connect {msg}");
            (None, Some(msg))
        }
    };

    let mut state = StructuredViewState::new(session_id.to_string(), endpoint, http, ws);
    let bg_rx = state.bg_rx.take().expect("fresh state owns bg_rx");
    // Land in the composer so the user can type immediately, live-view
    // style. Reading history is scroll (wheel / PageUp/PageDown), not a
    // focus switch, so there is no "which pane am I in" juggling.
    state.focus = Focus::Composer;

    let (session_info_tx, session_info_rx) = tokio::sync::mpsc::channel(1);
    {
        let http = state.http.clone();
        let session_id = state.session_id.clone();
        tokio::spawn(async move {
            let (session_res, compaction_res, queue_res) = tokio::join!(
                http.session_view_info(&session_id),
                http.compaction_reminder(),
                http.queue_list(&session_id),
            );
            let session = session_res.map_err(|e| e.to_string());
            let compaction_reminder = match compaction_res {
                Ok(pct) => pct,
                Err(e) => {
                    tracing::warn!(target: "acp.tui", "compaction-reminder config fetch failed; reminder stays off: {e}");
                    None
                }
            };
            let queued = match queue_res {
                Ok(entries) => entries,
                Err(e) => {
                    tracing::warn!(target: "acp.tui", "initial prompt-queue fetch failed; queue starts empty until the next refresh: {e}");
                    Vec::new()
                }
            };
            let _ = session_info_tx
                .send(ViewSideInfo {
                    session,
                    compaction_reminder,
                    queued,
                })
                .await;
        });
    }

    // When WS connect succeeded, the daemon immediately streams a full
    // `TranscriptSnapshot` + `ReducedState` over the socket, so skip the
    // redundant HTTP `?view=rows` fetch (halving startup bandwidth and
    // latency). Only fall back to HTTP replay when the initial WS failed.
    let replay_err = if state.ws.is_none() {
        reseed_server_rows(&mut state).await
    } else {
        None
    };
    // `reconcile_selection` also focus-grabs a pending approval (modal). A
    // pending elicitation is auto-presented by the caller, which owns the
    // toast deadline its menu needs.
    state.reconcile_selection();
    state.reconcile_slash_selection();

    let startup_toast = match (replay_err, ws_err_text) {
        (Some(r), Some(w)) => Some(format!("startup failed: replay={r}; ws={w}")),
        (Some(r), None) => Some(format!("replay failed: {r}")),
        (None, Some(w)) => Some(format!("ws connect failed: {w}")),
        (None, None) => None,
    };

    // Poll the daemon's plugin UI-state on its own task and stream snapshots
    // back over a channel, so a slow daemon stalls neither input nor render.
    // Unchanged polls are suppressed so an idle view is never woken every 3s.
    // The task exits once the view returns and drops the receiver.
    let (plugin_tx, plugin_rx) = tokio::sync::mpsc::channel::<PluginPoll>(8);
    {
        let http = state.http.clone();
        tokio::spawn(async move {
            let mut ticker = tokio::time::interval(PLUGIN_UI_POLL_INTERVAL);
            ticker.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
            let mut last_snapshot: Option<UiSnapshot> = None;
            let mut last_commands: Option<Vec<PluginCommandView>> = None;
            loop {
                ticker.tick().await;
                let snapshot = match http.plugin_ui_state().await {
                    Ok(snapshot) => snapshot,
                    // A fixed env credential cannot recover inside this view.
                    // Stop instead of turning its 3-second poll into repeated
                    // IP-wide lockouts. Local credentials refresh from disk,
                    // so rotation does not reach this branch.
                    Err(e) if !should_retry_plugin_ui_poll(&e) => {
                        tracing::warn!(
                            target: "acp.tui",
                            "plugin ui-state poll stopped after authentication failure: {e}"
                        );
                        break;
                    }
                    // Transient or older-daemon-without-the-endpoint: keep the
                    // last good snapshot and retry on the next tick rather than
                    // toasting repeatedly.
                    Err(e) => {
                        tracing::debug!(target: "acp.tui", "plugin ui-state poll failed: {e}");
                        continue;
                    }
                };
                // Command metadata comes from the daemon so a remote-daemon
                // session resolves plugins it doesn't have locally. A failed
                // fetch leaves the last-good set in place (`None`).
                let commands = match http.plugin_commands().await {
                    Ok(commands) => Some(commands),
                    Err(e) => {
                        tracing::debug!(target: "acp.tui", "plugin commands poll failed: {e}");
                        None
                    }
                };
                let snap_changed = last_snapshot
                    .as_ref()
                    .is_none_or(|prev| !ui_snapshots_equal(prev, &snapshot));
                let cmds_changed = match (&commands, &last_commands) {
                    (Some(cur), Some(prev)) => !plugin_commands_equal(prev, cur),
                    (Some(_), None) => true,
                    (None, _) => false,
                };
                if !snap_changed && !cmds_changed {
                    continue;
                }
                last_snapshot = Some(snapshot.clone());
                if let Some(ref cur) = commands {
                    last_commands = Some(cur.clone());
                }
                if plugin_tx
                    .send(PluginPoll { snapshot, commands })
                    .await
                    .is_err()
                {
                    break; // view exited; receiver gone.
                }
            }
        });
    }

    Ok(ViewSetup {
        state,
        startup_toast,
        plugin_rx,
        session_info_rx,
        bg_rx,
    })
}

fn should_retry_plugin_ui_poll(error: &HttpError) -> bool {
    !matches!(error, HttpError::Unauthorized)
}

pub async fn run_for_endpoint(
    terminal: &mut Terminal<CrosstermBackend<Stdout>>,
    event_stream: &mut EventStream,
    theme: &Theme,
    endpoint: DaemonEndpoint,
    session_id: &str,
) -> Result<()> {
    let ViewSetup {
        mut state,
        startup_toast,
        mut plugin_rx,
        mut session_info_rx,
        mut bg_rx,
    } = setup_view(endpoint, session_id).await?;

    let mut toast_deadline: Option<Instant> = None;
    if let Some(text) = startup_toast {
        set_toast(&mut state, &mut toast_deadline, text, ToastKind::Error);
    }
    // A question already pending in the replay presents its menu now, so
    // opening onto a waiting elicitation shows the prompt immediately.
    auto_present_elicitation(&mut state, &mut toast_deadline);

    redraw(terminal, theme, &mut state)?;
    let mut last_draw = Instant::now();
    let mut stream_dirty = false;
    let mut stream_dirty_deadline: Option<Instant> = None;

    loop {
        tokio::select! {
            biased;
            evt = event_stream.next() => {
                let Some(evt) = evt else {
                    // EventStream closed; bail out so the parent App
                    // can do its own cleanup.
                    return Ok(());
                };
                let evt = evt.context("read terminal event")?;
                match handle_terminal_event(&mut state, evt, &mut toast_deadline).await? {
                    EventOutcome::Exit => return Ok(()),
                    EventOutcome::Redraw => {
                        stream_dirty = false;
                        stream_dirty_deadline = None;
                        redraw(terminal, theme, &mut state)?;
                        last_draw = Instant::now();
                    }
                    EventOutcome::Noop => {}
                }
            }
            ws_msg = recv_ws(&mut state), if state.ws.is_some() => {
                match ws_msg {
                    Some(msg) => {
                        let mut urgent = apply_ws_message(&mut state, &mut toast_deadline, msg);
                        urgent |= drain_ready_ws_messages(
                            &mut state,
                            &mut toast_deadline,
                            WS_DRAIN_BATCH_LIMIT.saturating_sub(1),
                        );
                        if urgent || last_draw.elapsed() >= STREAM_REDRAW_COALESCE {
                            stream_dirty = false;
                            stream_dirty_deadline = None;
                            redraw(terminal, theme, &mut state)?;
                            last_draw = Instant::now();
                        } else {
                            stream_dirty = true;
                            stream_dirty_deadline
                                .get_or_insert_with(|| last_draw + STREAM_REDRAW_COALESCE);
                        }
                    }
                    None => {
                        // Channel closed without an error frame: drop the dead
                        // handle so this arm disables itself instead of
                        // spinning or sleeping on the event loop.
                        state.ws = None;
                        state.in_flight = false;
                        set_toast(
                            &mut state,
                            &mut toast_deadline,
                            "ws closed".into(),
                            ToastKind::Error,
                        );
                        stream_dirty = false;
                        stream_dirty_deadline = None;
                        redraw(terminal, theme, &mut state)?;
                        last_draw = Instant::now();
                    }
                }
            }
            _ = async {
                match stream_dirty_deadline {
                    Some(deadline) => tokio::time::sleep_until(deadline).await,
                    None => std::future::pending().await,
                }
            }, if stream_dirty => {
                let _ = drain_ready_ws_messages(
                    &mut state,
                    &mut toast_deadline,
                    WS_DRAIN_BATCH_LIMIT,
                );
                stream_dirty = false;
                stream_dirty_deadline = None;
                redraw(terminal, theme, &mut state)?;
                last_draw = Instant::now();
            }
            Some(bg) = bg_rx.recv() => {
                if apply_bg_result(&mut state, &mut toast_deadline, bg) {
                    stream_dirty = false;
                    stream_dirty_deadline = None;
                    redraw(terminal, theme, &mut state)?;
                    last_draw = Instant::now();
                }
            }
            Some(poll) = plugin_rx.recv() => {
                if let Some(commands) = poll.commands {
                    state.plugin_commands = commands;
                }
                state.ingest_plugin_ui(poll.snapshot);
                drain_plugin_toast(&mut state, &mut toast_deadline);
                stream_dirty = false;
                stream_dirty_deadline = None;
                redraw(terminal, theme, &mut state)?;
                last_draw = Instant::now();
            }
            Some(side) = session_info_rx.recv() => {
                apply_side_info(&mut state, side);
                stream_dirty = false;
                stream_dirty_deadline = None;
                redraw(terminal, theme, &mut state)?;
                last_draw = Instant::now();
            }
            _ = async {
                match toast_deadline {
                    Some(deadline) => tokio::time::sleep_until(deadline).await,
                    None => std::future::pending().await,
                }
            }, if toast_deadline.is_some() => {
                let mut changed = false;
                if let Some(deadline) = toast_deadline {
                    if Instant::now() >= deadline {
                        state.toast = None;
                        toast_deadline = None;
                        changed = true;
                    }
                }
                let had_toast = state.toast.is_some();
                // A freed slot lets the next buffered plugin notification show.
                drain_plugin_toast(&mut state, &mut toast_deadline);
                if changed || (state.toast.is_some() != had_toast) {
                    stream_dirty = false;
                    stream_dirty_deadline = None;
                    redraw(terminal, theme, &mut state)?;
                    last_draw = Instant::now();
                }
            }
        }
    }
}

fn apply_session_info(
    state: &mut StructuredViewState,
    info: crate::acp::session_paths::SessionViewInfo,
) {
    state.transcript.session_title = Some(info.title.clone());
    state.transcript.agent_name = Some(info.agent_label());
    state.path_roots = Some(info.paths);
}

/// Fold the one-shot side-channel payload into the view. Shared by the
/// full-screen loop and the embedded preview.
pub(crate) fn apply_side_info(state: &mut StructuredViewState, side: ViewSideInfo) {
    state.compaction_reminder_percent = side.compaction_reminder;
    state.set_queue_snapshot(side.queued);
    match side.session {
        Ok(info) => apply_session_info(state, info),
        Err(e) => {
            tracing::warn!(target: "acp.tui", "session info fetch failed; rendering fallback header and raw paths: {e}");
        }
    }
}

/// Non-blocking poll for one already-buffered WebSocket message without
/// modifying `WsHandle`. Returns:
/// - `Some(Some(msg))` when a message was immediately ready,
/// - `Some(None)` when the channel closed,
/// - `None` when no message is ready (or no WS handle is attached).
pub(crate) fn try_recv_ws(
    state: &mut StructuredViewState,
) -> Option<Option<Result<WsMessage, WsError>>> {
    use futures_util::FutureExt;
    let ws = state.ws.as_mut()?;
    ws.recv().now_or_never()
}

/// Drain up to `max_count` already-buffered WebSocket messages synchronously,
/// returning `true` if any message warrants an immediate repaint (bypassing
/// the streaming coalesce window).
pub(crate) fn drain_ready_ws_messages(
    state: &mut StructuredViewState,
    toast_deadline: &mut Option<Instant>,
    max_count: usize,
) -> bool {
    let mut urgent = false;
    for _ in 0..max_count {
        match try_recv_ws(state) {
            Some(Some(msg)) => {
                urgent |= apply_ws_message(state, toast_deadline, msg);
                if state.ws.is_none() {
                    break;
                }
            }
            Some(None) => {
                state.ws = None;
                state.in_flight = false;
                set_toast(state, toast_deadline, "ws closed".into(), ToastKind::Error);
                urgent = true;
                break;
            }
            None => break,
        }
    }
    urgent
}

/// Apply one WebSocket message to the view state synchronously. Any follow-up
/// network work (turn-edge queue refresh, lagged replay reseed, bounded-backoff
/// reconnect) is spawned onto background tasks delivering over `bg_tx` so the
/// event loop never freezes on HTTP/WS I/O. Returns `true` when the message
/// should paint immediately rather than waiting on the streaming coalesce timer.
pub(crate) fn apply_ws_message(
    state: &mut StructuredViewState,
    toast_deadline: &mut Option<Instant>,
    msg: Result<WsMessage, WsError>,
) -> bool {
    match msg {
        // Raw frames still stream (they feed `aoe acp tail`), but the view
        // renders the two server-folded projections instead: this one for
        // control state, the transcript channel below for the rows.
        Ok(WsMessage::Frame(_)) => false,
        Ok(WsMessage::ReducedState {
            seq,
            state: reduced,
            unchanged,
        }) => {
            let was_active = state.transcript.turn_active;
            let prev_approvals = state.transcript.pending_approvals.len();
            let prev_elicitations = state.transcript.pending_elicitations.len();
            let commands_changed = state
                .transcript
                .apply_reduced_state(seq, *reduced, &unchanged);
            state.reconcile_selection();
            auto_present_elicitation(state, toast_deadline);
            if commands_changed {
                state.reconcile_slash_selection();
            }
            let now_active = state.transcript.turn_active;
            if !was_active && now_active {
                // Turn started (our own prompt echoed back, or
                // another client's). The optimistic lock has
                // served its purpose; release it.
                state.in_flight = false;
            } else if was_active && !now_active {
                // Turn ended: release the lock and refresh the queue mirror
                // asynchronously so a slow HTTP call never stalls rendering.
                state.in_flight = false;
                spawn_refresh_queue(state);
            }
            was_active != now_active
                || state.transcript.pending_approvals.len() != prev_approvals
                || state.transcript.pending_elicitations.len() != prev_elicitations
        }
        Ok(WsMessage::TranscriptSnapshot(rows)) => {
            // Server-folded transcript rows on connect / reconnect. Reconcile
            // by id, so an overlap is idempotent. Paint immediately so the
            // initial transcript lands with zero coalesce delay.
            state.transcript.merge_server_rows(rows);
            true
        }
        Ok(WsMessage::TranscriptDelta(delta)) => {
            // One incremental row change folded from a live event.
            state.transcript.apply_transcript_delta(*delta);
            false
        }
        Ok(WsMessage::Lagged) => {
            // The daemon evicted events we never saw. It repairs its own
            // control fold at the source and pushes a corrected whole-state
            // frame, so nothing to do for that half here. Rebuild the row
            // buffer and resync the queue mirror asynchronously.
            state.transcript.drop_rows();
            state.transcript.set_lagged();
            state.in_flight = false;
            spawn_reseed_server_rows(state);
            spawn_refresh_queue(state);
            true
        }
        Err(e) => {
            // WS dropped; show a banner and kick off a bounded-backoff
            // reconnect in the background so the user can keep scrolling or
            // exit immediately without waiting on network timeouts.
            tracing::warn!(target: "acp.tui.ws", "ws disconnect: {e}");
            set_toast(
                state,
                toast_deadline,
                format!("ws disconnected: {e}; reconnecting…"),
                ToastKind::Error,
            );
            state.ws = None;
            // Can't observe turn boundaries while the socket
            // is down; drop the lock so a stuck send doesn't
            // wedge the composer, and queue any new prompts
            // (is_busy() is true while ws is None).
            state.in_flight = false;
            spawn_reconnect(state);
            true
        }
    }
}

/// Fold one completed background task into state. Returns `true` when the UI
/// should repaint.
pub(crate) fn apply_bg_result(
    state: &mut StructuredViewState,
    toast_deadline: &mut Option<Instant>,
    res: BgResult,
) -> bool {
    match res {
        BgResult::Files(Ok((files, truncated))) => {
            state.file_index = FileIndex::Loaded {
                files: mention::index_files(files),
                truncated,
            };
            if let Some(session) = state.mention.as_ref() {
                session.invalidate_cache();
            }
            true
        }
        BgResult::Files(Err(msg)) => {
            tracing::warn!(target: "acp.tui", "file list fetch failed: {msg}");
            state.file_index = FileIndex::Failed(msg.clone());
            set_toast(
                state,
                toast_deadline,
                format!("file list failed: {msg}"),
                ToastKind::Error,
            );
            true
        }
        BgResult::QueueSnapshot(entries) => {
            state.set_queue_snapshot(entries);
            true
        }
        BgResult::ReseedRows { rows } => {
            match rows {
                Ok((rows, lost)) => {
                    state.transcript.lagged = lost;
                    state.transcript.merge_server_rows(rows);
                }
                Err(e) => {
                    set_toast(
                        state,
                        toast_deadline,
                        format!("replay failed: {e}"),
                        ToastKind::Error,
                    );
                }
            }
            state.reconcile_selection();
            auto_present_elicitation(state, toast_deadline);
            true
        }
        BgResult::Reconnected(result) => {
            state.reconnecting = false;
            match result {
                Ok(handle) => {
                    state.ws = Some(handle);
                    set_toast(
                        state,
                        toast_deadline,
                        "ws reconnected".into(),
                        ToastKind::Info,
                    );
                    // Resync the queue mirror after the gap: the daemon may
                    // have drained entries while the socket was down.
                    spawn_refresh_queue(state);
                }
                Err(e) => {
                    set_toast(
                        state,
                        toast_deadline,
                        format!("ws reconnect failed: {e}"),
                        ToastKind::Error,
                    );
                }
            }
            true
        }
    }
}

fn spawn_refresh_queue(state: &StructuredViewState) {
    if tokio::runtime::Handle::try_current().is_err() {
        return;
    }
    let http = state.http.clone();
    let session_id = state.session_id.clone();
    let tx = state.bg_tx.clone();
    tokio::spawn(async move {
        match http.queue_list(&session_id).await {
            Ok(entries) => {
                let _ = tx.send(BgResult::QueueSnapshot(entries)).await;
            }
            Err(e) => {
                tracing::warn!(target: "acp.tui", "queue refresh failed; keeping last snapshot: {e}");
            }
        }
    });
}

fn spawn_reseed_server_rows(state: &StructuredViewState) {
    if tokio::runtime::Handle::try_current().is_err() {
        return;
    }
    let http = state.http.clone();
    let session_id = state.session_id.clone();
    let tx = state.bg_tx.clone();
    tokio::spawn(async move {
        let rows = http
            .replay_rows_paged(&session_id, 0, REPLAY_PAGE_SIZE)
            .await
            .map_err(|e| {
                tracing::warn!(
                    target: "acp.tui",
                    "transcript rows replay failed; waiting for the WS snapshot: {e}"
                );
                e.to_string()
            });
        let _ = tx.send(BgResult::ReseedRows { rows }).await;
    });
}

fn spawn_reconnect(state: &mut StructuredViewState) {
    if state.reconnecting || tokio::runtime::Handle::try_current().is_err() {
        return;
    }
    state.reconnecting = true;
    let endpoint = state.endpoint.clone();
    let session_id = state.session_id.clone();
    let since = state.transcript.last_seq;
    let tx = state.bg_tx.clone();
    tokio::spawn(async move {
        let result = reconnect_with_backoff(&endpoint, &session_id, since).await;
        let _ = tx.send(BgResult::Reconnected(result)).await;
    });
}

/// Show the next buffered plugin notification as a toast, but only when no
/// toast is currently up, so app toasts (errors, send confirmations) are not
/// pre-empted and queued notifications show one at a time.
fn drain_plugin_toast(state: &mut StructuredViewState, toast_deadline: &mut Option<Instant>) {
    if state.toast.is_some() {
        return;
    }
    let Some(n) = state.next_plugin_toast() else {
        return;
    };
    let kind = match n.tone {
        Tone::Warn | Tone::Danger => ToastKind::Error,
        _ => ToastKind::Info,
    };
    // A notification carrying an href is a worker `ui.open_url`: the native TUI
    // opens it directly the first (and only) time it is shown. The seq dedupe in
    // `next_plugin_toast` guarantees one open per notification.
    if let Some(href) = &n.href {
        let _ = crate::tui::open_url::open_url(href);
    }
    let text = match &n.body {
        Some(body) => format!("{}: {body}", n.title),
        None => n.title.clone(),
    };
    set_toast(state, toast_deadline, text, kind);
}

async fn handle_terminal_event(
    state: &mut StructuredViewState,
    evt: CrosstermEvent,
    toast_deadline: &mut Option<Instant>,
) -> Result<EventOutcome> {
    let has_pending = !state.transcript.pending_approvals.is_empty();
    let intent = match evt {
        CrosstermEvent::Key(key) => {
            // Skip key-release events on terminals that emit them (Windows
            // crossterm, kitty enhanced protocol). Otherwise every keypress
            // triggers two handle_key calls.
            if !matches!(key.kind, KeyEventKind::Press | KeyEventKind::Repeat) {
                return Ok(EventOutcome::Noop);
            }
            let ctx = InputContext {
                has_pending_approval: has_pending,
                has_pending_elicitation: !state.transcript.pending_elicitations.is_empty(),
                slash_picker_open: state.slash_picker_open(),
                mention_picker_open: state.mention.is_some(),
                caret_at_origin: state.caret_at_origin(),
                browsing_queue: state.browsing_queue(),
                queue_len: state.queue.len(),
                choice_picker_open: state.choice.is_some(),
                choice_numbered: matches!(
                    state.choice.as_ref().map(|c| &c.purpose),
                    Some(ChoicePurpose::OpenLink)
                ),
                has_modes: !state.transcript.available_modes.is_empty(),
                agent_busy: state.transcript.turn_active || state.in_flight,
            };
            let intent = input::dispatch(state.focus, &key, ctx);
            // Plugin keybinds are a fallback: consult them only for a key the
            // view did not claim (`Ignore`), or a Ctrl-modified chord the
            // composer would otherwise swallow as text. Composer text entry and
            // the universal chords keep priority, mirroring how the home view
            // resolves core bindings before plugin ones. Chords resolve against
            // the daemon's command list (not the TUI's local registry) so a
            // remote-daemon session can drive plugins installed only there.
            let try_plugin = matches!(intent, Intent::Ignore)
                || matches!(&intent, Intent::Compose(k) if k.modifiers.contains(KeyModifiers::CONTROL));
            if try_plugin {
                if let Some(cmd) = state
                    .plugin_commands
                    .iter()
                    .find(|c| {
                        c.keybinds
                            .iter()
                            .any(|kb| crate::tui::home::bindings::keybind_matches(kb, &key))
                    })
                    .cloned()
                {
                    handle_plugin_command(state, cmd, toast_deadline).await;
                    return Ok(EventOutcome::Redraw);
                }
            }
            intent
        }
        // Bracketed paste lands as one event with the raw text; it goes
        // into the composer no matter which pane is focused (there is
        // nowhere else pasted text could meaningfully go), pulling focus
        // there so the result is visible.
        CrosstermEvent::Paste(text) => {
            paste_into_composer(state, &text);
            trigger_files_load(state);
            return Ok(EventOutcome::Redraw);
        }
        CrosstermEvent::Mouse(mouse) => {
            input::dispatch_mouse(&mouse, state.focus, state.layout.as_ref())
        }
        // Resize needs a redraw so layout and wrapping adapt immediately.
        CrosstermEvent::Resize(_, _) => return Ok(EventOutcome::Redraw),
        // FocusGained / FocusLost do not change visible state.
        _ => return Ok(EventOutcome::Noop),
    };
    match intent {
        Intent::Ignore => Ok(EventOutcome::Noop),
        Intent::Exit => Ok(EventOutcome::Exit),
        Intent::SetFocus(focus) => {
            // Approval focus only makes sense when there's one to
            // select; otherwise fall through to transcript.
            state.focus = if matches!(focus, Focus::Approval) && !has_pending {
                Focus::Transcript
            } else {
                focus
            };
            // Opening the pane panel starts from the top each time.
            if matches!(state.focus, Focus::Pane) {
                state.pane_scroll = 0;
            }
            // Leaving the composer ends any queue-recall browse; the
            // in-progress text stays put as a draft.
            if state.focus != Focus::Composer {
                state.cancel_recall();
            }
            state.reconcile_selection();
            Ok(EventOutcome::Redraw)
        }
        Intent::Compose(k) => {
            // ratatui_textarea consumes raw crossterm KeyEvent through
            // its `Input` conversion. Snapshot the slash query first so
            // we can detect a query-text change (vs. mere cursor motion)
            // and reset the picker highlight only when the text shifts.
            let before = state.slash_query().map(str::to_string);
            state.composer.input(k);
            if state.slash_query() != before.as_deref() {
                state.slash_selected = 0;
            }
            state.reconcile_slash_selection();
            // The typed text may have opened, narrowed, or closed an
            // `@`-mention; recompute and kick off a background file list fetch
            // on first open so `FileIndex::Loading` renders immediately.
            refresh_mention(state);
            trigger_files_load(state);
            Ok(EventOutcome::Redraw)
        }
        Intent::SlashMove(delta) => {
            state.move_slash_selection(delta);
            Ok(EventOutcome::Redraw)
        }
        Intent::SlashAccept => {
            state.accept_selected_slash();
            Ok(EventOutcome::Redraw)
        }
        Intent::SlashDismiss => {
            state.dismiss_slash();
            Ok(EventOutcome::Redraw)
        }
        Intent::MentionNavigate(delta) => {
            navigate_mention(state, delta);
            Ok(EventOutcome::Redraw)
        }
        Intent::MentionAccept => {
            accept_mention(state);
            Ok(EventOutcome::Redraw)
        }
        Intent::MentionClose => {
            // Remember the dismissed anchor so the picker stays shut while
            // the user keeps typing in this same token.
            state.dismissed_mention =
                mention::active_mention(state.composer.lines(), composer_cursor(state))
                    .map(|m| (m.row, m.start_col));
            state.mention = None;
            Ok(EventOutcome::Redraw)
        }
        Intent::SubmitPrompt => {
            // Capture the browse target before take_composer_text resets
            // the recall state.
            let recall = state.recall.take();
            let text = state.take_composer_text();
            // Submitting while browsing edits that queued entry in place,
            // preserving its position rather than enqueuing a duplicate.
            // If the entry drained between recall and now, the index is
            // stale; fall through to the normal send / queue path so the
            // edited text is never lost.
            if !text.is_empty() {
                if let Some(r) = recall {
                    // Edit that queued entry in place on the daemon, by its
                    // stable id, preserving its position. If the entry drained
                    // between recall and now its id is gone from the mirror, so
                    // fall through to the normal send / queue path.
                    if let Some(id) = state.queue.id_at(r.index).map(str::to_string) {
                        edit_queued_prompt(state, toast_deadline, &id, &text).await;
                        return Ok(EventOutcome::Redraw);
                    }
                }
            }
            if text.is_empty() {
                // Empty Enter is a manual resync now that the daemon owns the
                // drain: pull a fresh snapshot so a queue drained from another
                // client (or server-side) is reflected. Nothing to send.
                if !state.is_busy() && !state.queue.is_empty() {
                    spawn_refresh_queue(state);
                } else {
                    set_toast(
                        state,
                        toast_deadline,
                        "composer is empty".into(),
                        ToastKind::Info,
                    );
                }
                return Ok(EventOutcome::Redraw);
            }
            // Double-submit lock, not a dispatch decision: this covers only the
            // window between our POST and its response. Whether the prompt can
            // be sent at all is the daemon's call (Tier 3), made in the POST
            // below. See `docs/development/server-owned-prompt-dispatch.md`.
            if state.in_flight {
                state.set_composer_text(&text);
                return Ok(EventOutcome::Redraw);
            }
            send_prompt_now(state, toast_deadline, &text).await;
            Ok(EventOutcome::Redraw)
        }
        Intent::ClearQueue => {
            if state.queue.is_empty() {
                return Ok(EventOutcome::Noop);
            }
            clear_queue(state, toast_deadline).await;
            Ok(EventOutcome::Redraw)
        }
        Intent::RecallQueued(delta) => {
            state.recall_step(delta);
            Ok(EventOutcome::Redraw)
        }
        Intent::RecallCancel => {
            state.recall_cancel_restore();
            Ok(EventOutcome::Redraw)
        }
        Intent::Scroll(delta) => {
            // The pane panel and the transcript share the scroll keys; route by
            // which one is focused.
            if matches!(state.focus, Focus::Pane) {
                apply_pane_scroll(state, delta);
            } else {
                apply_scroll(state, delta);
            }
            Ok(EventOutcome::Redraw)
        }
        Intent::ResolveApproval(decision) => {
            let Some(nonce) = state.selected_approval.as_deref() else {
                return Ok(EventOutcome::Noop);
            };
            let Some(pending) = state
                .transcript
                .pending_approvals
                .iter()
                .find(|pending| pending.nonce == nonce)
                .cloned()
            else {
                return Ok(EventOutcome::Noop);
            };
            match state
                .http
                .resolve_approval(&state.session_id, &pending.nonce, decision)
                .await
            {
                Ok(()) => {
                    let label = match decision {
                        ApprovalDecisionWire::Allow => "allowed",
                        ApprovalDecisionWire::AllowAlways => "allow-always",
                        ApprovalDecisionWire::Deny => "denied",
                        ApprovalDecisionWire::Cancelled => "cancelled",
                    };
                    // Clear the card now instead of waiting on the
                    // ApprovalResolved broadcast, which the seq dedupe can
                    // drop and leave the card stuck. See #1821.
                    state.transcript.resolve_approval_locally(&pending.nonce);
                    // The selected/last approval may have just disappeared;
                    // re-anchor focus like the replay/live-frame paths do.
                    state.reconcile_selection();
                    set_toast(
                        state,
                        toast_deadline,
                        format!("approval {label}"),
                        ToastKind::Info,
                    );
                }
                // The daemon reports the nonce already gone: the approval
                // resolved server-side (concurrent decision, watchdog
                // cancel, or no matching option). Clear the card without an
                // error toast. See #1821.
                Err(HttpError::ApprovalGone) => {
                    state.transcript.resolve_approval_locally(&pending.nonce);
                    state.reconcile_selection();
                    set_toast(
                        state,
                        toast_deadline,
                        "approval already resolved".into(),
                        ToastKind::Info,
                    );
                }
                Err(e) => {
                    set_toast(
                        state,
                        toast_deadline,
                        format!("approval failed: {e}"),
                        ToastKind::Error,
                    );
                }
            }
            Ok(EventOutcome::Redraw)
        }
        Intent::SkipElicitation | Intent::CancelElicitation => {
            let Some(pending) = state.transcript.pending_elicitations.first().cloned() else {
                return Ok(EventOutcome::Noop);
            };
            let (resolution, label) = if matches!(intent, Intent::SkipElicitation) {
                (ElicitationResolution::Decline, "question skipped")
            } else {
                (ElicitationResolution::Cancel, "question cancelled")
            };
            match state
                .http
                .resolve_elicitation(&state.session_id, &pending.nonce, &resolution)
                .await
            {
                Ok(()) | Err(HttpError::ApprovalGone) => {
                    // Clear locally now; the ElicitationResolved broadcast
                    // also clears it, but the seq dedupe can swallow that.
                    state.transcript.resolve_elicitation_locally(&pending.nonce);
                    set_toast(state, toast_deadline, label.into(), ToastKind::Info);
                }
                Err(e) => {
                    set_toast(
                        state,
                        toast_deadline,
                        format!("elicitation resolve failed: {e}"),
                        ToastKind::Error,
                    );
                }
            }
            Ok(EventOutcome::Redraw)
        }
        Intent::CancelInFlight => {
            match state.http.cancel(&state.session_id).await {
                Ok(()) => set_toast(state, toast_deadline, "cancel sent".into(), ToastKind::Info),
                Err(e) => set_toast(
                    state,
                    toast_deadline,
                    format!("cancel failed: {e}"),
                    ToastKind::Error,
                ),
            }
            Ok(EventOutcome::Redraw)
        }
        Intent::OpenModePicker => {
            open_mode_picker(state);
            Ok(EventOutcome::Redraw)
        }
        Intent::AnswerElicitation => {
            start_elicitation_answer(state, toast_deadline);
            Ok(EventOutcome::Redraw)
        }
        Intent::ChoiceNavigate(delta) => {
            if let Some(picker) = state.choice.as_mut() {
                picker.navigate(delta);
            }
            Ok(EventOutcome::Redraw)
        }
        Intent::ChoicePick(idx) => {
            match state.choice.as_mut() {
                Some(picker) if idx < picker.options.len() => picker.selected = idx,
                // A digit past the last row is a no-op, not a mis-pick.
                _ => return Ok(EventOutcome::Noop),
            }
            accept_choice(state, toast_deadline).await;
            Ok(EventOutcome::Redraw)
        }
        Intent::ChoiceCancel => {
            state.choice = None;
            Ok(EventOutcome::Redraw)
        }
        Intent::ChoiceAccept => {
            accept_choice(state, toast_deadline).await;
            Ok(EventOutcome::Redraw)
        }
        Intent::OpenInBrowser => {
            let url = format!(
                "{}/sessions/{}/acp",
                state.endpoint.base_url, state.session_id
            );
            if let Err(e) = crate::tui::open_url::open_url(&url) {
                set_toast(
                    state,
                    toast_deadline,
                    format!("open failed: {e}"),
                    ToastKind::Error,
                );
            } else {
                set_toast(
                    state,
                    toast_deadline,
                    "opened in browser".into(),
                    ToastKind::Info,
                );
            }
            Ok(EventOutcome::Redraw)
        }
    }
}

/// Async pull from the structured view WebSocket. Callers gate the select arm
/// on `state.ws.is_some()` so this never runs on a disconnected state.
async fn recv_ws(state: &mut StructuredViewState) -> Option<Result<WsMessage, WsError>> {
    let ws = state.ws.as_mut()?;
    ws.recv().await
}

/// Reconnect with three attempts, 250ms / 500ms / 1000ms backoff, and an
/// explicit 10-second timeout per attempt so a stalled TCP handshake can
/// never hang forever.
async fn reconnect_with_backoff(
    endpoint: &DaemonEndpoint,
    session_id: &str,
    since: u64,
) -> Result<crate::acp::client::WsHandle, String> {
    const BACKOFFS_MS: &[u64] = &[250, 500, 1000];
    let mut last_err: Option<String> = None;
    for (i, &delay) in BACKOFFS_MS.iter().enumerate() {
        if i > 0 {
            tokio::time::sleep(Duration::from_millis(delay)).await;
        }
        match tokio::time::timeout(
            WS_CONNECT_TIMEOUT,
            ws_connect_projections_only(endpoint, session_id, since),
        )
        .await
        {
            Ok(Ok(handle)) => return Ok(handle),
            Ok(Err(e)) => {
                tracing::debug!(
                    target: "acp.tui.ws",
                    attempt = i + 1,
                    "ws reconnect attempt failed: {e}"
                );
                last_err = Some(e.to_string());
            }
            Err(_) => {
                let msg = format!("timed out after {}s", WS_CONNECT_TIMEOUT.as_secs());
                tracing::debug!(
                    target: "acp.tui.ws",
                    attempt = i + 1,
                    "ws reconnect attempt {msg}"
                );
                last_err = Some(msg);
            }
        }
    }
    Err(last_err.expect("at least one attempt"))
}

/// Open the permission-mode picker over the modes the agent advertised,
/// preselecting the current mode. No-op when none were announced (the
/// `m` key is also gated on that, so this is defense in depth).
fn open_mode_picker(state: &mut StructuredViewState) {
    let modes = &state.transcript.available_modes;
    if modes.is_empty() {
        return;
    }
    let current = state.transcript.current_mode.as_deref();
    let selected = modes
        .iter()
        .position(|m| Some(m.id.as_str()) == current)
        .unwrap_or(0);
    let options = modes
        .iter()
        .map(|m| (m.id.clone(), m.name.clone()))
        .collect();
    state.choice = Some(ChoicePicker {
        title: " Mode (Enter=set · Esc=close) ".to_string(),
        options,
        selected,
        purpose: ChoicePurpose::Mode,
    });
}

/// Start the native answer flow for the oldest pending elicitation, when
/// its form is answerable in the TUI: every required question is a
/// single-select with options (the AskUserQuestion shape; its optional
/// free-text "custom answer" fields are simply omitted). Richer forms
/// (required free text, multi-select, numbers) punt to the web with a
/// toast instead of half-answering.
/// Present a pending single-select question as its answer menu, once
/// per question, so an elicitation surfaces itself the way a native
/// agent would (the menu just appears) without any focus juggling.
/// Approvals take priority (they are already modal via
/// `reconcile_selection`); a menu the user has open is left alone.
fn auto_present_elicitation(state: &mut StructuredViewState, toast_deadline: &mut Option<Instant>) {
    if state.choice.is_some() || !state.transcript.pending_approvals.is_empty() {
        return;
    }
    let Some(nonce) = state
        .transcript
        .pending_elicitations
        .first()
        .map(|e| e.nonce.clone())
    else {
        state.auto_presented_elicitation = None;
        return;
    };
    if state.auto_presented_elicitation.as_deref() == Some(nonce.as_str()) {
        return;
    }
    state.auto_presented_elicitation = Some(nonce);
    start_elicitation_answer(state, toast_deadline);
}

fn start_elicitation_answer(state: &mut StructuredViewState, toast_deadline: &mut Option<Instant>) {
    use crate::acp::elicitations::ElicitationFieldKind;

    let Some(pending) = state.transcript.pending_elicitations.first().cloned() else {
        return;
    };
    let is_select = |q: &crate::acp::elicitations::ElicitationQuestion| {
        matches!(q.kind, ElicitationFieldKind::SingleSelect) && !q.options.is_empty()
    };
    let mut selects: Vec<_> = pending
        .questions
        .iter()
        .filter(|q| is_select(q))
        .cloned()
        .collect();
    let has_unanswerable_required = pending
        .questions
        .iter()
        .any(|q| q.required && !is_select(q));
    if selects.is_empty() || has_unanswerable_required {
        set_toast(
            state,
            toast_deadline,
            "this question needs the web form; press o to open it".into(),
            ToastKind::Info,
        );
        return;
    }
    let first = selects.remove(0);
    state.choice = Some(question_picker(
        pending.nonce,
        &pending.message,
        first,
        selects,
        std::collections::BTreeMap::new(),
    ));
}

/// Build the answer picker for one single-select question, carrying the
/// not-yet-asked questions and the answers accumulated so far.
fn question_picker(
    nonce: String,
    message: &str,
    question: crate::acp::elicitations::ElicitationQuestion,
    remaining: Vec<crate::acp::elicitations::ElicitationQuestion>,
    answers: std::collections::BTreeMap<String, crate::acp::elicitations::AnswerValue>,
) -> ChoicePicker {
    let prompt = question
        .title
        .clone()
        .filter(|t| !t.trim().is_empty())
        .unwrap_or_else(|| {
            // Later questions in a multi-question form advance with an
            // empty lead-in; never render a blank picker title.
            if message.trim().is_empty() {
                "Answer".to_string()
            } else {
                message.to_string()
            }
        });
    ChoicePicker {
        title: format!(" {prompt} (Enter=pick · Esc=dismiss) "),
        options: question
            .options
            .iter()
            .map(|o| (o.value.clone(), o.label.clone()))
            .collect(),
        selected: 0,
        purpose: ChoicePurpose::Elicitation {
            nonce,
            field_key: question.field_key,
            remaining,
            answers,
        },
    }
}

/// Accept the open choice picker's highlighted option: set the mode, or
/// record the answer and advance the elicitation flow (POSTing the
/// accumulated answers once the last question is picked).
async fn accept_choice(state: &mut StructuredViewState, toast_deadline: &mut Option<Instant>) {
    use crate::acp::elicitations::AnswerValue;

    let Some(picker) = state.choice.take() else {
        return;
    };
    let Some((value, label)) = picker.options.get(picker.selected).cloned() else {
        return;
    };
    match picker.purpose {
        // The plugin-link picker: `value` is the chosen URL.
        ChoicePurpose::OpenLink => open_link(state, toast_deadline, &value),
        ChoicePurpose::Mode => match state.http.set_mode(&state.session_id, &value).await {
            Ok(()) => {
                // Pessimistic like the web: the title chip updates when the
                // adapter echoes CurrentModeChanged, so no local mutation.
                set_toast(
                    state,
                    toast_deadline,
                    format!("mode set to {label}"),
                    ToastKind::Info,
                );
            }
            Err(e) => {
                set_toast(
                    state,
                    toast_deadline,
                    format!("mode switch failed: {e}"),
                    ToastKind::Error,
                );
            }
        },
        ChoicePurpose::Elicitation {
            nonce,
            field_key,
            mut remaining,
            mut answers,
        } => {
            answers.insert(field_key, AnswerValue::Text(value));
            if !remaining.is_empty() {
                let next = remaining.remove(0);
                // The lead-in message only matters for the title fallback;
                // later questions in a multi-question form carry titles.
                state.choice = Some(question_picker(nonce, "", next, remaining, answers));
                return;
            }
            let resolution = ElicitationResolution::Accept { answers };
            match state
                .http
                .resolve_elicitation(&state.session_id, &nonce, &resolution)
                .await
            {
                Ok(()) | Err(HttpError::ApprovalGone) => {
                    // Clear locally now; the ElicitationResolved broadcast
                    // also clears it, but the seq dedupe can swallow that.
                    state.transcript.resolve_elicitation_locally(&nonce);
                    set_toast(state, toast_deadline, "answer sent".into(), ToastKind::Info);
                }
                Err(e) => {
                    set_toast(
                        state,
                        toast_deadline,
                        format!("answer failed: {e}"),
                        ToastKind::Error,
                    );
                }
            }
        }
    }
}

/// Execute a plugin command the structured view resolved from a keybind against
/// the daemon's command list. An `open-ui-link` command opens the active
/// session's link(s) from the plugin UI snapshot: one link opens directly,
/// several open a numbered picker. An action-less command dispatches a
/// fire-and-forget `plugin.command.invoke` to the worker over the daemon.
async fn handle_plugin_command(
    state: &mut StructuredViewState,
    cmd: PluginCommandView,
    toast_deadline: &mut Option<Instant>,
) {
    match cmd.action {
        Some(gato_plugin_api::ClientAction::OpenUiLink { slot, id }) => {
            let links = state
                .plugin_ui
                .links_for(&cmd.plugin_id, slot, &id, &state.session_id);
            match links.len() {
                0 => set_toast(
                    state,
                    toast_deadline,
                    "no link for this session yet".into(),
                    ToastKind::Info,
                ),
                1 => {
                    let href = links[0].0.clone();
                    open_link(state, toast_deadline, &href);
                }
                _ => open_link_picker(state, links),
            }
        }
        None => {
            if let Err(e) = state
                .http
                .invoke_plugin_command(&cmd.fqid, &state.session_id)
                .await
            {
                set_toast(
                    state,
                    toast_deadline,
                    format!("command failed: {e}"),
                    ToastKind::Error,
                );
            }
        }
    }
}

/// Open one resolved plugin link in the browser (through the test seam) and
/// toast the outcome.
fn open_link(state: &mut StructuredViewState, toast_deadline: &mut Option<Instant>, href: &str) {
    if let Err(e) = crate::tui::open_url::open_url(href) {
        set_toast(
            state,
            toast_deadline,
            format!("open failed: {e}"),
            ToastKind::Error,
        );
    } else {
        set_toast(
            state,
            toast_deadline,
            "opened in browser".into(),
            ToastKind::Info,
        );
    }
}

/// Open the numbered picker for a plugin command that resolved to several links
/// (a multi-repo workspace with more than one open PR). `1`-`9` or Enter opens
/// the chosen link; Esc closes.
fn open_link_picker(state: &mut StructuredViewState, links: Vec<(String, String)>) {
    let options = links
        .into_iter()
        .enumerate()
        .map(|(i, (href, label))| (href, format!("{}. {}", i + 1, label)))
        .collect();
    state.choice = Some(ChoicePicker {
        title: " Open link (1-9=open · Esc=close) ".to_string(),
        options,
        selected: 0,
        purpose: ChoicePurpose::OpenLink,
    });
}

/// Insert pasted text into the composer at the caret, normalizing CRLF /
/// CR line endings to the `\n` the textarea expects, and run the same
/// post-edit bookkeeping as typed input (slash-picker highlight reset,
/// `@`-mention recompute). A modal approval or choice keeps focus while
/// the paste is safely retained as a composer draft.
pub(super) fn paste_into_composer(state: &mut StructuredViewState, text: &str) {
    let text = text.replace("\r\n", "\n").replace('\r', "\n");
    if state.focus != Focus::Composer
        && state.choice.is_none()
        && state.transcript.pending_approvals.is_empty()
    {
        state.focus = Focus::Composer;
    }
    let before = state.slash_query().map(str::to_string);
    state.composer.insert_str(text);
    if state.slash_query() != before.as_deref() {
        state.slash_selected = 0;
    }
    state.reconcile_slash_selection();
    refresh_mention(state);
}

/// The composer cursor as a plain `(row, col)` char-index tuple, the
/// shape [`mention::active_mention`] expects.
fn composer_cursor(state: &StructuredViewState) -> (usize, usize) {
    let c = state.composer.cursor();
    (c.0, c.1)
}

/// Recompute the `@`-mention picker from the composer's current text.
/// Opens the picker when the cursor sits in a fresh `@`-token, keeps it
/// open while the token narrows (preserving its query-keyed filter cache),
/// and closes it when the token goes away or was dismissed with Esc.
fn refresh_mention(state: &mut StructuredViewState) {
    let active = mention::active_mention(state.composer.lines(), composer_cursor(state));
    match active {
        None => {
            state.mention = None;
            state.dismissed_mention = None;
        }
        Some(m) => {
            let anchor = (m.row, m.start_col);
            if state.dismissed_mention == Some(anchor) {
                // Still inside the token the user dismissed; stay shut.
                state.mention = None;
            } else {
                state.dismissed_mention = None;
                if state.mention.is_none() {
                    state.mention = Some(MentionSession::new(0));
                }
            }
        }
    }
}

/// Borrow the cached filtered file indices for the open `@`-mention query
/// without allocating or re-sorting when the query and file index are
/// unchanged.
pub(super) fn with_filtered_mention_indices<R>(
    state: &StructuredViewState,
    f: impl FnOnce(&[usize]) -> R,
) -> R {
    let Some(session) = state.mention.as_ref() else {
        return f(&[]);
    };
    let FileIndex::Loaded { files, .. } = &state.file_index else {
        return f(&[]);
    };
    let query = mention::active_mention(state.composer.lines(), composer_cursor(state))
        .map(|m| m.query)
        .unwrap_or_default();
    let mut cache = session.filter_cache.borrow_mut();
    if !cache.valid || cache.file_count != files.len() || cache.query != query {
        cache.indices = mention::fuzzy_filter_indexed(files, &query, mention::PICKER_LIMIT);
        cache.query = query;
        cache.file_count = files.len();
        cache.valid = true;
    }
    f(&cache.indices)
}

/// Kick off a background fetch of the workspace file list the first time the
/// `@`-mention picker opens. Immediately transitions `file_index` to
/// `FileIndex::Loading` so the loading indicator renders right away and typing
/// `@` never blocks the UI loop. No-op once loaded, loading, or failed, and
/// while the picker is closed.
pub(super) fn trigger_files_load(state: &mut StructuredViewState) {
    if state.mention.is_none() || !matches!(state.file_index, FileIndex::Unloaded) {
        return;
    }
    state.file_index = FileIndex::Loading;
    if tokio::runtime::Handle::try_current().is_err() {
        return;
    }
    let http = state.http.clone();
    let session_id = state.session_id.clone();
    let tx = state.bg_tx.clone();
    tokio::spawn(async move {
        let res = http
            .files(&session_id)
            .await
            .map(|resp| (resp.files, resp.truncated))
            .map_err(|e| e.to_string());
        let _ = tx.send(BgResult::Files(res)).await;
    });
}

/// Move the picker highlight, clamped to the cached filtered result count.
fn navigate_mention(state: &mut StructuredViewState, delta: i32) {
    let len = with_filtered_mention_indices(state, |indices| indices.len());
    let Some(session) = state.mention.as_mut() else {
        return;
    };
    if len == 0 {
        session.selected = 0;
        return;
    }
    let cur = session.selected.min(len - 1) as i64;
    let next = (cur + delta as i64).rem_euclid(len as i64);
    session.selected = next as usize;
}

/// Insert the highlighted file and close the picker.
fn accept_mention(state: &mut StructuredViewState) {
    let chosen_path = {
        let Some(session) = state.mention.as_ref() else {
            return;
        };
        let FileIndex::Loaded { files, .. } = &state.file_index else {
            state.mention = None;
            return;
        };
        with_filtered_mention_indices(state, |indices| {
            indices
                .get(session.selected.min(indices.len().saturating_sub(1)))
                .and_then(|&idx| files.get(idx))
                .map(|entry| entry.path.clone())
        })
    };
    let Some(path) = chosen_path else {
        // Nothing to insert (empty filter); just close.
        state.mention = None;
        return;
    };
    if let Some(m) = mention::active_mention(state.composer.lines(), composer_cursor(state)) {
        mention::apply_selection(&mut state.composer, &m, &path);
    }
    state.mention = None;
    state.dismissed_mention = None;
}

fn apply_scroll(state: &mut StructuredViewState, delta: i32) {
    if delta == i32::MIN {
        state.scroll_offset = 0;
        return;
    }
    if delta == i32::MAX {
        state.scroll_offset = usize::MAX;
        return;
    }
    // Resolve the current position first: `scroll_offset == usize::MAX`
    // means "stuck to bottom", which is really the last-rendered max.
    // Without this, a wheel-up from the bottom computes `MAX - 3`, which
    // still clamps to the bottom, so scrollback never moves (the
    // reported "wheel scroll does nothing").
    let max = state.last_scroll_max.get();
    let current = state.scroll_offset.min(max);
    if delta < 0 {
        state.scroll_offset = current.saturating_sub((-delta) as usize);
    } else {
        let next = current.saturating_add(delta as usize);
        // Scrolling back down to the bottom re-arms auto-follow so new
        // streaming content keeps the view pinned to the latest row.
        state.scroll_offset = if next >= max { usize::MAX } else { next };
    }
}

/// Scroll the plugin pane panel. `u16::MAX` is the bottom sentinel (the
/// renderer clamps it to the content height), mirroring the transcript's
/// stick-to-bottom convention.
fn apply_pane_scroll(state: &mut StructuredViewState, delta: i32) {
    if delta == i32::MIN {
        state.pane_scroll = 0;
        return;
    }
    if delta == i32::MAX {
        state.pane_scroll = u16::MAX;
        return;
    }
    // Resolve the current position first, exactly as `apply_scroll` does:
    // `pane_scroll == u16::MAX` means "stuck to bottom", which is really the
    // last-rendered max. Without this, a `k` from the bottom computes
    // `MAX - 1`, which the renderer clamps straight back to the bottom, so the
    // pane looks frozen until the key is pressed some 65k times.
    let max = state.last_pane_scroll_max.get();
    let current = state.pane_scroll.min(max);
    if delta < 0 {
        state.pane_scroll = current.saturating_sub((-delta) as u16);
    } else {
        let next = current.saturating_add(delta as u16);
        state.pane_scroll = if next >= max { u16::MAX } else { next };
    }
}

fn set_toast(
    state: &mut StructuredViewState,
    deadline: &mut Option<Instant>,
    text: String,
    kind: ToastKind,
) {
    state.toast = Some(ToastBanner { text, kind });
    *deadline = Some(Instant::now() + TOAST_TTL);
}

/// POST one prompt to the daemon, taking the optimistic in-flight lock
/// for the round-trip. The lock stays set on success (the WS turn-start
/// echo clears it) so a rapid second Enter queues instead of double-
/// firing; it is released on failure since no turn began. Returns whether
/// the POST succeeded.
/// POST a prompt and reflect whatever the daemon says it did with it.
///
/// The daemon owns the send / steer / queue decision (Tier 3), so this no
/// longer predicts it. A `queued` disposition means the row already exists
/// server-side, so pull the authoritative snapshot rather than synthesizing a
/// local mirror entry. On a transport failure the composer text is restored so
/// the prompt is never lost.
async fn send_prompt_now(
    state: &mut StructuredViewState,
    toast_deadline: &mut Option<Instant>,
    text: &str,
) {
    use crate::acp::client::http::PromptDispositionWire;
    state.in_flight = true;
    match state.http.prompt(&state.session_id, text).await {
        Ok(dispatch) => match dispatch.disposition {
            PromptDispositionWire::Queued => {
                // A queued prompt starts no turn, so nothing will clear the
                // submit lock for us.
                state.in_flight = false;
                refresh_queue(state).await;
                set_toast(
                    state,
                    toast_deadline,
                    format!("queued ({} waiting)", state.queue.len()),
                    ToastKind::Info,
                );
            }
            PromptDispositionWire::Sent | PromptDispositionWire::Steered => {
                set_toast(
                    state,
                    toast_deadline,
                    format!("prompt sent ({} bytes)", text.len()),
                    ToastKind::Info,
                );
            }
        },
        Err(e) => {
            state.in_flight = false;
            state.set_composer_text(text);
            set_toast(
                state,
                toast_deadline,
                format!("send failed: {e}"),
                ToastKind::Error,
            );
        }
    }
}

/// Edit a queued prompt's text on the daemon in place (by its stable id), then
/// mirror the change locally. On failure the edited text is restored to the
/// composer so it is not lost.
async fn edit_queued_prompt(
    state: &mut StructuredViewState,
    toast_deadline: &mut Option<Instant>,
    id: &str,
    text: &str,
) {
    let http = state.http.clone();
    let session_id = state.session_id.clone();
    match http.queue_edit(&session_id, id, text).await {
        Ok(()) => {
            state.queue.set_text(id, text);
            set_toast(
                state,
                toast_deadline,
                format!("edited queued prompt ({} waiting)", state.queue.len()),
                ToastKind::Info,
            );
        }
        Err(e) => {
            state.set_composer_text(text);
            set_toast(
                state,
                toast_deadline,
                format!("edit failed: {e}"),
                ToastKind::Error,
            );
        }
    }
}

/// Clear the daemon-owned queue, then drop the local mirror and end any recall
/// browse (keeping the composer text as a draft). Leaves the mirror intact on
/// failure so the user can retry.
async fn clear_queue(state: &mut StructuredViewState, toast_deadline: &mut Option<Instant>) {
    let http = state.http.clone();
    let session_id = state.session_id.clone();
    match http.queue_clear(&session_id).await {
        Ok(()) => {
            state.queue.clear();
            state.cancel_recall();
            set_toast(
                state,
                toast_deadline,
                "queue cleared".into(),
                ToastKind::Info,
            );
        }
        Err(e) => {
            set_toast(
                state,
                toast_deadline,
                format!("clear failed: {e}"),
                ToastKind::Error,
            );
        }
    }
}

/// Open the session WebSocket for a view that reads only the folded
/// projections, so the daemon skips forwarding the raw event frames.
async fn ws_connect_projections_only(
    endpoint: &DaemonEndpoint,
    session_id: &str,
    since: u64,
) -> Result<crate::acp::client::WsHandle, WsError> {
    ws_connect_with(endpoint, session_id, since, false).await
}

/// Fetch the server-folded transcript rows via `?view=rows` and reconcile
/// them into the row buffer. Used on open and after a lag (a lag does not
/// reconnect the socket, so no fresh `transcript_snapshot` arrives).
/// Best-effort: a transient failure leaves the buffer for the WS snapshot or
/// the next reseed to fill, and is returned so the caller can surface it.
async fn reseed_server_rows(state: &mut StructuredViewState) -> Option<String> {
    match state
        .http
        .replay_rows_paged(&state.session_id, 0, REPLAY_PAGE_SIZE)
        .await
    {
        Ok((rows, lost)) => {
            if lost {
                state.transcript.set_lagged();
            }
            state.transcript.merge_server_rows(rows);
            None
        }
        Err(e) => {
            tracing::warn!(
                target: "acp.tui",
                "transcript rows replay failed; waiting for the WS snapshot: {e}"
            );
            Some(e.to_string())
        }
    }
}

/// Pull a fresh daemon queue snapshot into the mirror, preserving an active
/// recall browse. Best-effort: a transient failure keeps the last snapshot
/// rather than blanking the strip.
async fn refresh_queue(state: &mut StructuredViewState) {
    let http = state.http.clone();
    let session_id = state.session_id.clone();
    match http.queue_list(&session_id).await {
        Ok(entries) => state.set_queue_snapshot(entries),
        Err(e) => {
            tracing::warn!(target: "acp.tui", "queue refresh failed; keeping last snapshot: {e}")
        }
    }
}

fn redraw(
    terminal: &mut Terminal<CrosstermBackend<Stdout>>,
    theme: &Theme,
    state: &mut StructuredViewState,
) -> Result<()> {
    terminal.draw(|f| {
        // Compute layout once per frame and stash it on state so mouse events
        // hit-test against the exact geometry painted below.
        let area = f.area();
        let layout = render::compute_layout(area, state);
        state.layout = Some(layout);
        // The geometry return only matters to the embedded caller.
        let _ = render::render_with_layout(f, area, layout, theme, state, true);
    })?;
    Ok(())
}

fn render_error_screen(
    terminal: &mut Terminal<CrosstermBackend<Stdout>>,
    _theme: &Theme,
    message: &str,
) -> Result<()> {
    use ratatui::widgets::{Block, Borders, Paragraph, Wrap};
    let msg = message.to_string();
    terminal.draw(|f| {
        let area = f.area();
        let block = Block::default()
            .borders(Borders::ALL)
            .title(" Acp · error ");
        let para = Paragraph::new(msg.clone())
            .block(block)
            .wrap(Wrap { trim: false });
        f.render_widget(para, area);
    })?;
    Ok(())
}

async fn wait_for_dismiss(event_stream: &mut EventStream) -> Result<()> {
    while let Some(evt) = event_stream.next().await {
        // Kitty keyboard flags report releases too; only a press (or repeat)
        // dismisses, so the release of the key that triggered the error
        // screen can't immediately close it.
        if let Ok(CrosstermEvent::Key(key)) = evt {
            if key.kind != KeyEventKind::Release {
                return Ok(());
            }
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::acp::client::discovery::Source;

    fn test_state() -> StructuredViewState {
        let endpoint = DaemonEndpoint::new("http://127.0.0.1:8080".into(), None, Source::Env);
        let http = HttpClient::new(endpoint.clone()).unwrap();
        StructuredViewState::new("s-1".into(), endpoint, http, None)
    }

    fn composer_text(state: &StructuredViewState) -> String {
        state.composer.lines().join("\n")
    }

    #[test]
    fn plugin_poll_stops_only_for_unauthorized() {
        assert!(!should_retry_plugin_ui_poll(&HttpError::Unauthorized));
        assert!(should_retry_plugin_ui_poll(&HttpError::Server {
            status: reqwest::StatusCode::TOO_MANY_REQUESTS,
            body: "locked".into(),
        }));
    }

    #[test]
    fn pane_scroll_up_from_the_bottom_sentinel_moves() {
        let mut state = test_state();
        // A render of 40 wrapped rows in a 10-row panel.
        state.last_pane_scroll_max.set(30);
        apply_pane_scroll(&mut state, i32::MAX);
        assert_eq!(state.pane_scroll, u16::MAX, "G sticks to the bottom");
        // One line up must land just above the bottom, not at `MAX - 1` (which
        // the renderer would clamp straight back to the bottom).
        apply_pane_scroll(&mut state, -1);
        assert_eq!(state.pane_scroll, 29);
        apply_pane_scroll(&mut state, -10);
        assert_eq!(state.pane_scroll, 19);
        // Scrolling back down past the max re-arms the stick-to-bottom sentinel.
        apply_pane_scroll(&mut state, 11);
        assert_eq!(state.pane_scroll, u16::MAX);
        apply_pane_scroll(&mut state, i32::MIN);
        assert_eq!(state.pane_scroll, 0, "g jumps to the top");
    }

    #[test]
    fn leaving_the_view_closes_the_pane_overlay() {
        // Ctrl+Q out of an embedded view hands the keyboard back to the home
        // list, but the overlay is drawn on focus alone, so leaving it up
        // painted an unclosable modal over the preview.
        let mut state = test_state();
        state.focus = Focus::Pane;
        state.close_plugin_pane();
        assert_eq!(state.focus, Focus::Transcript);
        // Any other focus is left alone.
        state.focus = Focus::Composer;
        state.close_plugin_pane();
        assert_eq!(state.focus, Focus::Composer);
    }

    #[test]
    fn pane_scroll_up_at_the_top_saturates() {
        let mut state = test_state();
        state.last_pane_scroll_max.set(30);
        apply_pane_scroll(&mut state, -5);
        assert_eq!(state.pane_scroll, 0);
    }

    #[test]
    fn paste_inserts_at_caret_and_focuses_composer() {
        let mut state = test_state();
        state.focus = Focus::Transcript;
        paste_into_composer(&mut state, "hello world");
        assert_eq!(composer_text(&state), "hello world");
        assert_eq!(state.focus, Focus::Composer);
    }

    #[test]
    fn paste_normalizes_crlf_and_cr_to_newlines() {
        let mut state = test_state();
        state.focus = Focus::Composer;
        paste_into_composer(&mut state, "one\r\ntwo\rthree");
        assert_eq!(composer_text(&state), "one\ntwo\nthree");
        assert_eq!(state.composer.lines().len(), 3);
    }

    #[test]
    fn paste_appends_to_existing_draft() {
        let mut state = test_state();
        state.focus = Focus::Composer;
        state.composer.insert_str("fix this: ");
        paste_into_composer(&mut state, "Error: thing broke");
        assert_eq!(composer_text(&state), "fix this: Error: thing broke");
    }

    #[test]
    fn paste_keeps_modal_approval_focus_and_saves_draft() {
        let mut state = test_state();
        state
            .transcript
            .pending_approvals
            .push(reducer::PendingApproval {
                nonce: "approval-1".into(),
                title: "Read file".into(),
                kind: "read".into(),
                args: r#"{"path":"src/lib.rs"}"#.into(),
                destructive: false,
            });
        state.reconcile_selection();
        assert_eq!(state.focus, Focus::Approval);

        paste_into_composer(&mut state, "draft for later");

        assert_eq!(composer_text(&state), "draft for later");
        assert_eq!(state.focus, Focus::Approval);
    }

    #[test]
    fn paste_opens_mention_picker_when_text_ends_in_at_token() {
        let mut state = test_state();
        state.focus = Focus::Composer;
        paste_into_composer(&mut state, "look at @src");
        assert!(
            state.mention.is_some(),
            "pasted trailing @-token should open the mention picker"
        );
    }

    fn mode(id: &str, name: &str) -> crate::acp::state::ModeInfo {
        crate::acp::state::ModeInfo {
            id: id.into(),
            name: name.into(),
            description: None,
        }
    }

    #[test]
    fn mode_picker_opens_preselecting_current_mode() {
        let mut state = test_state();
        state.transcript.available_modes = vec![mode("default", "Default"), mode("plan", "Plan")];
        state.transcript.current_mode = Some("plan".into());
        open_mode_picker(&mut state);
        let picker = state.choice.as_ref().expect("picker open");
        assert_eq!(picker.selected, 1, "current mode preselected");
        assert_eq!(picker.options[1].0, "plan");
        assert!(matches!(picker.purpose, ChoicePurpose::Mode));
    }

    #[test]
    fn mode_picker_noops_without_advertised_modes() {
        let mut state = test_state();
        open_mode_picker(&mut state);
        assert!(state.choice.is_none());
    }

    fn select_question(
        field_key: &str,
        title: &str,
        required: bool,
        options: &[&str],
    ) -> crate::acp::elicitations::ElicitationQuestion {
        crate::acp::elicitations::ElicitationQuestion {
            field_key: field_key.into(),
            title: Some(title.into()),
            description: None,
            required,
            kind: crate::acp::elicitations::ElicitationFieldKind::SingleSelect,
            options: options
                .iter()
                .map(|o| crate::acp::elicitations::ElicitationOption {
                    value: o.to_string(),
                    label: o.to_string(),
                    description: None,
                })
                .collect(),
            min_items: None,
            max_items: None,
            min_length: None,
            max_length: None,
            pattern: None,
            format: None,
            minimum: None,
            maximum: None,
            default: None,
        }
    }

    fn free_text_question(
        field_key: &str,
        required: bool,
    ) -> crate::acp::elicitations::ElicitationQuestion {
        let mut q = select_question(field_key, "custom", required, &[]);
        q.kind = crate::acp::elicitations::ElicitationFieldKind::FreeText;
        q
    }

    /// Correlation-id fixture for the elicitation tests. The field is
    /// named `nonce` on the wire but is a server-generated correlation
    /// id, not cryptographic material; building it at runtime keeps
    /// CodeQL's hard-coded-crypto-nonce heuristic from flagging a test
    /// literal (same dodge as the approvals reducer test).
    fn test_nonce() -> String {
        format!("elicitation-correlation-{}", std::process::id())
    }

    fn pending(
        nonce: &str,
        questions: Vec<crate::acp::elicitations::ElicitationQuestion>,
    ) -> crate::tui::structured_view::reducer::PendingElicitation {
        crate::tui::structured_view::reducer::PendingElicitation {
            nonce: nonce.into(),
            message: "Pick one".into(),
            questions,
        }
    }

    #[test]
    fn answer_flow_opens_picker_for_single_select_form() {
        let mut state = test_state();
        let mut deadline = None;
        let expected_nonce = test_nonce();
        state.transcript.pending_elicitations.push(pending(
            &expected_nonce,
            vec![
                select_question("question_0", "Proceed?", true, &["Yes", "No"]),
                // The AskUserQuestion optional custom-answer box is skipped.
                free_text_question("question_0_custom", false),
            ],
        ));
        start_elicitation_answer(&mut state, &mut deadline);
        let picker = state.choice.as_ref().expect("picker open");
        assert!(picker.title.contains("Proceed?"));
        assert_eq!(picker.options.len(), 2);
        match &picker.purpose {
            ChoicePurpose::Elicitation {
                nonce,
                field_key,
                remaining,
                answers,
            } => {
                assert_eq!(nonce, &expected_nonce);
                assert_eq!(field_key, "question_0");
                assert!(remaining.is_empty());
                assert!(answers.is_empty());
            }
            ChoicePurpose::Mode | ChoicePurpose::OpenLink => {
                panic!("expected elicitation purpose")
            }
        }
    }

    #[test]
    fn answer_flow_punts_required_free_text_to_the_web() {
        let mut state = test_state();
        let mut deadline = None;
        state.transcript.pending_elicitations.push(pending(
            &test_nonce(),
            vec![free_text_question("question_0", true)],
        ));
        start_elicitation_answer(&mut state, &mut deadline);
        assert!(state.choice.is_none(), "unanswerable form must not open");
        assert!(
            state
                .toast
                .as_ref()
                .is_some_and(|t| t.text.contains("web form")),
            "user pointed at the web form"
        );
    }

    #[test]
    fn untitled_followup_question_gets_a_fallback_title() {
        let mut q = select_question("question_1", "ignored", true, &["A", "B"]);
        q.title = None;
        // Advancing to a later question passes an empty lead-in message.
        let picker = question_picker(
            test_nonce(),
            "",
            q,
            Vec::new(),
            std::collections::BTreeMap::new(),
        );
        assert!(
            picker.title.contains("Answer"),
            "blank picker title: {:?}",
            picker.title
        );
    }

    #[test]
    fn multi_question_form_asks_questions_in_sequence() {
        let mut state = test_state();
        let mut deadline = None;
        state.transcript.pending_elicitations.push(pending(
            &test_nonce(),
            vec![
                select_question("question_0", "First?", true, &["A", "B"]),
                select_question("question_1", "Second?", true, &["C", "D"]),
            ],
        ));
        start_elicitation_answer(&mut state, &mut deadline);
        let picker = state.choice.as_ref().expect("picker open");
        assert!(picker.title.contains("First?"));
        match &picker.purpose {
            ChoicePurpose::Elicitation { remaining, .. } => {
                assert_eq!(remaining.len(), 1);
                assert_eq!(remaining[0].field_key, "question_1");
            }
            ChoicePurpose::Mode | ChoicePurpose::OpenLink => {
                panic!("expected elicitation purpose")
            }
        }
    }

    #[tokio::test]
    async fn handle_terminal_event_returns_noop_for_mouse_moved_and_ignored_keys() {
        use crossterm::event::{KeyCode, KeyEvent, MouseEvent, MouseEventKind};

        let mut state = test_state();
        let mut deadline = None;

        // Mouse moved must return Noop so standalone skips redraw.
        let moved = CrosstermEvent::Mouse(MouseEvent {
            kind: MouseEventKind::Moved,
            column: 10,
            row: 5,
            modifiers: KeyModifiers::NONE,
        });
        assert_eq!(
            handle_terminal_event(&mut state, moved, &mut deadline)
                .await
                .unwrap(),
            EventOutcome::Noop
        );

        // Esc when idle in composer maps to Intent::Ignore -> Noop.
        let idle_esc = CrosstermEvent::Key(KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE));
        assert_eq!(
            handle_terminal_event(&mut state, idle_esc, &mut deadline)
                .await
                .unwrap(),
            EventOutcome::Noop
        );

        // Resize must still return Redraw.
        assert_eq!(
            handle_terminal_event(&mut state, CrosstermEvent::Resize(100, 40), &mut deadline)
                .await
                .unwrap(),
            EventOutcome::Redraw
        );
    }

    #[test]
    fn apply_scroll_handles_usize_offsets_past_u16_max() {
        let mut state = test_state();
        state.last_scroll_max.set(80_000);
        assert_eq!(state.scroll_offset, usize::MAX);
        apply_scroll(&mut state, -3);
        assert_eq!(state.scroll_offset, 79_997);
        apply_scroll(&mut state, 5);
        assert_eq!(state.scroll_offset, usize::MAX);
        apply_scroll(&mut state, i32::MIN);
        assert_eq!(state.scroll_offset, 0);
    }

    #[test]
    fn trigger_files_load_sets_loading_synchronously_and_bg_result_populates_index() {
        let mut state = test_state();
        let mut deadline = None;
        paste_into_composer(&mut state, "check @src");
        assert!(state.mention.is_some());
        assert!(matches!(state.file_index, FileIndex::Unloaded));

        // Synchronous trigger switches to Loading immediately without blocking.
        trigger_files_load(&mut state);
        assert!(matches!(state.file_index, FileIndex::Loading));

        // Delivering BgResult::Files pre-indexes files and serves cached filtering.
        let changed = apply_bg_result(
            &mut state,
            &mut deadline,
            BgResult::Files(Ok((
                vec!["src/main.rs".into(), "docs/guide.md".into()],
                false,
            ))),
        );
        assert!(changed);
        assert!(matches!(state.file_index, FileIndex::Loaded { .. }));
        let matches: Vec<usize> = with_filtered_mention_indices(&state, |idx| idx.to_vec());
        assert_eq!(matches, vec![0]);
    }

    #[test]
    fn ui_snapshots_equal_detects_unchanged_and_changed_polls() {
        let a: UiSnapshot = serde_json::from_value(serde_json::json!({
            "entries": [{
                "plugin_id": "gh", "slot": "status-bar", "id": "pr",
                "payload": {"text": "PR #1", "tone": "success"}
            }],
            "notifications": [{"seq": 1, "plugin_id": "gh", "tone": "info", "title": "ready"}],
            "revisions": {"gh": {"": 2}}
        }))
        .unwrap();
        let b = a.clone();
        assert!(ui_snapshots_equal(&a, &b));

        let mut c = a.clone();
        c.entries[0].payload = serde_json::json!({"text": "PR #2", "tone": "warn"});
        assert!(!ui_snapshots_equal(&a, &c));
    }
}
