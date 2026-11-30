//! Embedded (preview-pane) variant of the structured view.
//!
//! The full-screen loop in the parent module owns the terminal and the
//! event stream for the duration of the view. The embedded variant
//! instead lives inside the home screen's `App` loop, rendering into
//! the preview pane while the session list stays visible, mirroring
//! how live-send drives a terminal agent without leaving the home view.
//!
//! Split of responsibilities with the `App` loop:
//! - [`EmbeddedView::next_event`] is the cancel-safe await the App's
//!   `tokio::select!` races against its other arms. It only ever awaits
//!   channel receives, so dropping the future mid-poll loses nothing.
//! - [`EmbeddedView::apply_event`] runs in the winning arm's body
//!   (never cancelled) and may perform HTTP work: replay rehydration,
//!   queue drains, the bounded-backoff reconnect.
//! - Terminal input routes through [`EmbeddedView::handle_event`],
//!   which shares the parent module's intent dispatcher, so keybindings
//!   cannot drift from the full-screen view.

use anyhow::Result;
use crossterm::event::Event as CrosstermEvent;
use ratatui::layout::Rect;
use ratatui::text::Line;
use ratatui::Frame;
use tokio::time::Instant;

use super::state::{StructuredViewState, ToastKind};
use super::{
    apply_bg_result, apply_ws_message, drain_plugin_toast, drain_ready_ws_messages,
    handle_terminal_event, render, set_toast, setup_view, BgResult, EventOutcome, PluginPoll,
    ViewSetup, WS_DRAIN_BATCH_LIMIT,
};
use crate::acp::client::{DaemonEndpoint, WsError, WsMessage};
use crate::tui::styles::Theme;

/// One event surfaced by [`EmbeddedView::next_event`], applied by
/// [`EmbeddedView::apply_event`]. The two-phase shape exists for
/// cancellation safety; see the module docs.
pub enum EmbeddedEvent {
    /// A WebSocket message, or `None` when the ws channel closed.
    Ws(Option<Result<WsMessage, WsError>>),
    Plugin(PluginPoll),
    SessionInfo(super::ViewSideInfo),
    Bg(BgResult),
}

pub struct EmbeddedView {
    state: StructuredViewState,
    toast_deadline: Option<Instant>,
    plugin_rx: tokio::sync::mpsc::Receiver<PluginPoll>,
    session_info_rx: tokio::sync::mpsc::Receiver<super::ViewSideInfo>,
    bg_rx: tokio::sync::mpsc::Receiver<BgResult>,
    /// Preview vs. interactive. A view is mounted (streaming, rendered
    /// in the preview pane) as soon as its session is selected, but the
    /// keyboard only routes to it once activated (Enter), the same
    /// preview-then-enter model terminal sessions use for live-send.
    active: bool,
}

impl EmbeddedView {
    /// Connect to `session_id` on an already-located daemon: hydrate
    /// the transcript, open the WebSocket, spawn the side-channel
    /// tasks. Startup errors (replay/ws) surface as a toast rather
    /// than a hard failure, matching the full-screen view. Starts in
    /// preview (inactive) state.
    pub async fn connect(endpoint: DaemonEndpoint, session_id: &str) -> Result<Self> {
        let ViewSetup {
            state,
            startup_toast,
            plugin_rx,
            session_info_rx,
            bg_rx,
        } = setup_view(endpoint, session_id).await?;
        let mut view = Self {
            state,
            toast_deadline: None,
            plugin_rx,
            session_info_rx,
            bg_rx,
            active: false,
        };
        if let Some(text) = startup_toast {
            set_toast(
                &mut view.state,
                &mut view.toast_deadline,
                text,
                ToastKind::Error,
            );
        }
        // A question already pending in the replay presents its menu now.
        super::auto_present_elicitation(&mut view.state, &mut view.toast_deadline);
        Ok(view)
    }

    /// Test constructor: a mounted, non-activated view over a state that
    /// never talks to a daemon. Lets App-level tests drive the paste-drain
    /// handoff without a live connection.
    #[cfg(test)]
    pub(crate) fn for_test(session_id: &str) -> Self {
        let endpoint = crate::acp::client::DaemonEndpoint::new(
            "http://127.0.0.1:8080".into(),
            None,
            crate::acp::client::discovery::Source::Env,
        );
        let http =
            crate::acp::client::HttpClient::new(endpoint.clone()).expect("fake endpoint client");
        let mut state = crate::tui::structured_view::StructuredViewState::new(
            session_id.into(),
            endpoint,
            http,
            None,
        );
        let bg_rx = state.bg_rx.take().expect("fresh state has bg_rx");
        Self {
            state,
            toast_deadline: None,
            plugin_rx: tokio::sync::mpsc::channel(1).1,
            session_info_rx: tokio::sync::mpsc::channel(1).1,
            bg_rx,
            active: false,
        }
    }

    /// Composer content, joined on newlines: test read for the paste-drain
    /// handoff.
    #[cfg(test)]
    pub(crate) fn composer_text(&self) -> String {
        self.state.composer.lines().join("\n")
    }

    /// The session this view is streaming.
    pub fn session_id(&self) -> &str {
        &self.state.session_id
    }

    /// Whether the keyboard is routed to this view (interactive) rather
    /// than the home list (preview).
    pub fn is_active(&self) -> bool {
        self.active
    }

    /// Enter interactive mode: the composer takes the keyboard and the
    /// caret shows. Focus returns to the composer so typing works at
    /// once (a pending approval re-grabs it on the next reconcile).
    pub fn activate(&mut self) {
        self.active = true;
        if matches!(self.state.focus, super::input::Focus::Transcript) {
            self.state.focus = super::input::Focus::Composer;
        }
    }

    /// Leave interactive mode back to a read-only preview (Ctrl+Q). The
    /// view stays mounted and streaming.
    ///
    /// Drops the plugin pane overlay on the way out (#2467): it is modal and
    /// keyed off focus alone, so leaving it up would paint an unclosable panel
    /// over the home preview, with the keyboard already back on the home list.
    pub fn deactivate(&mut self) {
        self.active = false;
        self.state.close_plugin_pane();
    }

    /// Await the next daemon-side event. Cancel-safe: only channel
    /// receives are awaited, so the App loop may freely race this
    /// against terminal input and drop the losing future. With no live
    /// WebSocket the ws arm pends forever and only the side channels
    /// can wake us, mirroring the full-screen loop's do-not-spin
    /// behavior after a failed reconnect.
    pub async fn next_event(&mut self) -> EmbeddedEvent {
        let has_ws = self.state.ws.is_some();
        tokio::select! {
            msg = async {
                self.state
                    .ws
                    .as_mut()
                    .expect("guarded by has_ws")
                    .recv()
                    .await
            }, if has_ws => EmbeddedEvent::Ws(msg),
            Some(bg) = self.bg_rx.recv() => EmbeddedEvent::Bg(bg),
            Some(poll) = self.plugin_rx.recv() => EmbeddedEvent::Plugin(poll),
            Some(side) = self.session_info_rx.recv() => EmbeddedEvent::SessionInfo(side),
        }
    }

    /// Apply one event from [`next_event`], draining up to 127 additional
    /// ready WebSocket messages in the same batch. Returns `true` when the
    /// event should trigger an immediate repaint (bypassing streaming repaint
    /// coalescing), or `false` when it may coalesce onto the dirty timer.
    pub async fn apply_event(&mut self, event: EmbeddedEvent) -> bool {
        match event {
            EmbeddedEvent::Ws(Some(msg)) => {
                let mut urgent = apply_ws_message(&mut self.state, &mut self.toast_deadline, msg);
                urgent |= drain_ready_ws_messages(
                    &mut self.state,
                    &mut self.toast_deadline,
                    WS_DRAIN_BATCH_LIMIT.saturating_sub(1),
                );
                urgent
            }
            EmbeddedEvent::Ws(None) => {
                // Channel closed without an error frame: treat as a
                // disconnect so `next_event` stops polling the dead
                // handle and is_busy() queues new prompts.
                self.state.ws = None;
                self.state.in_flight = false;
                set_toast(
                    &mut self.state,
                    &mut self.toast_deadline,
                    "ws closed".into(),
                    ToastKind::Error,
                );
                true
            }
            EmbeddedEvent::Plugin(poll) => {
                if let Some(commands) = poll.commands {
                    self.state.plugin_commands = commands;
                }
                self.state.ingest_plugin_ui(poll.snapshot);
                drain_plugin_toast(&mut self.state, &mut self.toast_deadline);
                true
            }
            EmbeddedEvent::SessionInfo(side) => {
                super::apply_side_info(&mut self.state, side);
                true
            }
            EmbeddedEvent::Bg(res) => {
                apply_bg_result(&mut self.state, &mut self.toast_deadline, res)
            }
        }
    }

    /// Drain up to `WS_DRAIN_BATCH_LIMIT` already-buffered WS messages right
    /// before a coalesced streaming paint.
    pub fn drain_ready_ws(&mut self) {
        let _ = drain_ready_ws_messages(
            &mut self.state,
            &mut self.toast_deadline,
            WS_DRAIN_BATCH_LIMIT,
        );
    }

    /// Route one terminal event (key / paste / mouse) through the
    /// shared intent dispatcher.
    pub async fn handle_event(&mut self, evt: CrosstermEvent) -> Result<EventOutcome> {
        handle_terminal_event(&mut self.state, evt, &mut self.toast_deadline).await
    }

    /// Periodic housekeeping driven by the App's refresh ticker:
    /// expire the toast and surface the next queued plugin
    /// notification. Returns `true` when something visible changed.
    pub fn tick(&mut self) -> bool {
        let mut changed = false;
        if let Some(deadline) = self.toast_deadline {
            if Instant::now() >= deadline {
                self.state.toast = None;
                self.toast_deadline = None;
                changed = true;
            }
        }
        let had_toast = self.state.toast.is_some();
        drain_plugin_toast(&mut self.state, &mut self.toast_deadline);
        changed || (self.state.toast.is_some() != had_toast)
    }

    /// Render into `area` (the home view's preview body). Computes layout once
    /// per frame and stashes it on state so mouse events hit-test against what
    /// is actually on screen. Returns the transcript geometry so the home view
    /// can point its drag-select machinery at the painted rows.
    pub fn render(
        &mut self,
        frame: &mut Frame,
        area: Rect,
        theme: &Theme,
    ) -> Option<render::TranscriptGeometry> {
        if area.width == 0 || area.height == 0 {
            return None;
        }
        // The home view may have painted placeholder content under us
        // this frame; the structured renderer assumes an empty buffer
        // (it grew up full-screen) and skips cells with no content, so
        // reset the area first or stale text shows through.
        frame.render_widget(ratatui::widgets::Clear, area);
        let layout = render::compute_layout(area, &self.state);
        self.state.layout = Some(layout);
        Some(render::render_with_layout(
            frame,
            area,
            layout,
            theme,
            &self.state,
            self.active,
        ))
    }

    /// Ensure the wrapped line cache is warm at `width` (reusing any theme the
    /// renderer already painted with) and return `(cache_generation, total_lines)`.
    pub fn wrapped_cache_meta(&self, width: u16) -> (u64, usize) {
        let mut cache = self.state.render_cache.borrow_mut();
        cache.ensure_updated(&self.state, None, width);
        (cache.generation(), cache.total_lines())
    }

    /// Borrow one cached wrapped line by absolute index in O(log B) without
    /// rebuilding or cloning the transcript.
    pub fn with_wrapped_line<R>(
        &self,
        width: u16,
        line_idx: usize,
        f: impl FnOnce(Option<&Line<'static>>) -> R,
    ) -> R {
        let mut cache = self.state.render_cache.borrow_mut();
        cache.ensure_updated(&self.state, None, width);
        cache.with_line_at(line_idx, f)
    }

    /// Visit cached wrapped lines in `[start, end)` in O(log B + (end - start))
    /// without cloning the transcript.
    pub fn for_each_wrapped_line(
        &self,
        width: u16,
        start: usize,
        end: usize,
        f: impl FnMut(usize, &Line<'static>),
    ) {
        let mut cache = self.state.render_cache.borrow_mut();
        cache.ensure_updated(&self.state, None, width);
        cache.for_each_line_in_range(start, end, f);
    }

    /// Paste text into the composer, focusing it if needed, then kick off a
    /// non-blocking file index load when the paste leaves an open `@`-mention.
    pub async fn paste_text_with_file_load(&mut self, text: &str) {
        super::paste_into_composer(&mut self.state, text);
        super::trigger_files_load(&mut self.state);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::acp::transcript::{TranscriptModel, TranscriptRow};
    use ratatui::backend::TestBackend;
    use ratatui::Terminal;

    fn rows_for(texts: &[&str]) -> Vec<TranscriptRow> {
        let mut m = TranscriptModel::new();
        for (i, t) in texts.iter().enumerate() {
            m.apply_event(
                i as u64 + 1,
                &crate::acp::state::Event::UserPromptSent {
                    prompt_id: None,
                    text: (*t).into(),
                    attachments: Vec::new(),
                },
            );
        }
        m.rows().to_vec()
    }

    fn render_into(view: &mut EmbeddedView, w: u16, h: u16) -> Option<render::TranscriptGeometry> {
        let theme = Theme::default();
        let mut term = Terminal::new(TestBackend::new(w, h)).unwrap();
        let mut geom = None;
        term.draw(|f| {
            geom = view.render(f, Rect::new(0, 0, w, h), &theme);
        })
        .unwrap();
        geom
    }

    #[test]
    fn starts_inactive_and_activation_toggles_focus() {
        let mut view = EmbeddedView::for_test("s-embed");
        assert_eq!(view.session_id(), "s-embed");
        assert!(!view.is_active());
        view.state.focus = super::super::input::Focus::Transcript;
        view.activate();
        assert!(view.is_active());
        assert!(matches!(
            view.state.focus,
            super::super::input::Focus::Composer
        ));
        view.deactivate();
        assert!(!view.is_active());
    }

    #[test]
    fn render_skips_empty_area_and_survives_tiny_areas() {
        let mut view = EmbeddedView::for_test("s-1");
        view.state
            .transcript
            .merge_server_rows(rows_for(&["hello", "world"]));
        // Zero-sized areas render nothing and report no geometry.
        assert!(render_into(&mut view, 0, 0).is_none());
        assert!(render_into(&mut view, 10, 0).is_none());
        assert!(render_into(&mut view, 0, 10).is_none());
        // Tiny but non-empty areas must not panic.
        for (w, h) in [(1, 1), (2, 2), (10, 5), (80, 24)] {
            let geom = render_into(&mut view, w, h);
            assert!(geom.is_some(), "{w}x{h} should produce geometry");
            assert!(view.state.layout.is_some());
        }
    }

    #[test]
    fn tick_expires_toast_once_deadline_passes() {
        let mut view = EmbeddedView::for_test("s-1");
        assert!(!view.tick(), "idle tick reports no change");
        set_toast(
            &mut view.state,
            &mut view.toast_deadline,
            "boom".into(),
            ToastKind::Error,
        );
        // Deadline is in the future: toast stays.
        assert!(!view.tick());
        assert!(view.state.toast.is_some());
        view.toast_deadline = Some(Instant::now());
        assert!(view.tick(), "expiring the toast is a visible change");
        assert!(view.state.toast.is_none());
        assert!(view.toast_deadline.is_none());
    }

    #[test]
    fn wrapped_cache_accessors_agree_with_each_other() {
        let mut view = EmbeddedView::for_test("s-1");
        view.state
            .transcript
            .merge_server_rows(rows_for(&["first prompt", "second prompt"]));
        let (gen_a, total) = view.wrapped_cache_meta(40);
        assert!(total > 0);
        // Warm cache: same generation on a repeat call at the same width.
        let (gen_b, total_b) = view.wrapped_cache_meta(40);
        assert_eq!(gen_a, gen_b);
        assert_eq!(total, total_b);

        let mut visited = Vec::new();
        view.for_each_wrapped_line(40, 0, total, |idx, _| visited.push(idx));
        assert_eq!(visited, (0..total).collect::<Vec<_>>());
        assert!(view.with_wrapped_line(40, 0, |l| l.is_some()));
        assert!(view.with_wrapped_line(40, total, |l| l.is_none()));
    }

    #[tokio::test]
    async fn paste_focuses_composer_and_inserts_text() {
        let mut view = EmbeddedView::for_test("s-1");
        view.state.focus = super::super::input::Focus::Transcript;
        view.paste_text_with_file_load("line one\r\nline two").await;
        assert_eq!(view.composer_text(), "line one\nline two");
        assert!(matches!(
            view.state.focus,
            super::super::input::Focus::Composer
        ));
    }
}
