//! Remote home screen for cross-machine structured view attach.
//!
//! Activated when `AOE_DAEMON_URL` is set at startup (or `--daemon-url`
//! is passed on the CLI). Fetches the daemon's session list via
//! `GET /api/sessions`, filters to structured view-mode sessions (the only
//! kind that's meaningful to drive cross-machine; tmux PTYs can't be
//! attached remotely without SSH'ing into the host first), and lets
//! the user open one with Enter.
//!
//! Local-only operations are absent rather than disabled: a remote
//! session can't be `tmux attach`-ed from this machine, can't run
//! `aoe stop`, can't have its files edited locally. The web dashboard
//! covers the long-tail of remote management; this view's only job is
//! to be a fast lane into the structured view transcript + composer for a
//! known remote session.

mod render;

use std::io::Stdout;

use anyhow::Result;
use crossterm::event::{Event as CrosstermEvent, EventStream, KeyCode, KeyEventKind};
use futures_util::StreamExt;
use ratatui::backend::CrosstermBackend;
use ratatui::Terminal;
use serde::Deserialize;

use crate::acp::client::discovery::DaemonEndpoint;
use crate::acp::client::HttpClient;
use crate::plugin::ui_state::UiSnapshot;
use crate::session::config::{
    resolve_theme_colors, resolve_theme_name, resolve_theme_palette_mode,
};
use crate::tui::styles::Theme;

/// Subset of `/api/sessions`'s `SessionResponse` we need. `serde` skips
/// unknown fields by default; we capture only the columns the remote
/// picker renders, so server-side additions don't break clients.
#[derive(Debug, Clone, Deserialize)]
pub struct RemoteSession {
    pub id: String,
    pub title: String,
    pub project_path: String,
    #[serde(default)]
    pub status: String,
    /// How the remote session renders. Defaults to `terminal` so an older
    /// daemon's response (which omits the field) still deserialises.
    #[serde(default)]
    pub view: crate::session::View,
}

pub struct RemoteHomeState {
    pub endpoint: DaemonEndpoint,
    pub sessions: Vec<RemoteSession>,
    pub cursor: usize,
    pub status_text: Option<String>,
    pub last_error: Option<String>,
    pub loading: bool,
    /// Latest plugin UI-state snapshot, fetched with the session list so the
    /// rows can show each session's `row-column` status (#2948). Empty until
    /// the first fetch, and after one that failed.
    pub plugin_ui: UiSnapshot,
}

impl RemoteHomeState {
    pub fn new(endpoint: DaemonEndpoint) -> Self {
        Self {
            endpoint,
            sessions: Vec::new(),
            cursor: 0,
            status_text: None,
            last_error: None,
            loading: true,
            plugin_ui: UiSnapshot::default(),
        }
    }

    pub fn move_cursor(&mut self, delta: i32) {
        let len = self.sessions.len();
        if len == 0 {
            self.cursor = 0;
            return;
        }
        let cur = self.cursor as i32;
        let next = (cur + delta).rem_euclid(len as i32);
        self.cursor = next as usize;
    }
}

/// Set up alternate-screen terminal, run the remote home loop, tear it
/// down. Invoked from `tui::run` when `AOE_DAEMON_URL` is set.
pub async fn run_standalone(endpoint: DaemonEndpoint) -> Result<()> {
    use std::io;
    use std::io::IsTerminal;

    if !io::stdin().is_terminal() {
        anyhow::bail!("stdin is not a terminal; `aoe` needs an interactive TTY");
    }

    let mosh_active = std::env::var_os("MOSH_CONNECTION").is_some();
    let _terminal_guard = crate::tui::TerminalGuard::enter(!mosh_active, mosh_active)?;
    let backend = CrosstermBackend::new(io::stdout());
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

    let result = run(&mut terminal, &mut event_stream, &theme, endpoint).await;
    drop(terminal);
    result
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum RemoteEventOutcome {
    Ignore,
    Redraw,
    Refresh,
    OpenSelected,
    Quit,
}

fn handle_event(state: &mut RemoteHomeState, evt: &CrosstermEvent) -> RemoteEventOutcome {
    match evt {
        CrosstermEvent::Resize(_, _) => RemoteEventOutcome::Redraw,
        CrosstermEvent::Key(key) => {
            if !matches!(key.kind, KeyEventKind::Press | KeyEventKind::Repeat) {
                return RemoteEventOutcome::Ignore;
            }
            match key.code {
                KeyCode::Char('q') | KeyCode::Esc => RemoteEventOutcome::Quit,
                KeyCode::Char('r') => RemoteEventOutcome::Refresh,
                KeyCode::Down | KeyCode::Char('j') => {
                    state.move_cursor(1);
                    RemoteEventOutcome::Redraw
                }
                KeyCode::Up | KeyCode::Char('k') => {
                    state.move_cursor(-1);
                    RemoteEventOutcome::Redraw
                }
                KeyCode::Enter => RemoteEventOutcome::OpenSelected,
                _ => RemoteEventOutcome::Redraw,
            }
        }
        _ => RemoteEventOutcome::Ignore,
    }
}

async fn run(
    terminal: &mut Terminal<CrosstermBackend<Stdout>>,
    event_stream: &mut EventStream,
    theme: &Theme,
    endpoint: DaemonEndpoint,
) -> Result<()> {
    let mut state = RemoteHomeState::new(endpoint);
    refresh(&mut state).await;
    terminal.draw(|f| render::render(f, f.area(), theme, &state))?;

    while let Some(evt) = event_stream.next().await {
        let Ok(evt) = evt else { return Ok(()) };
        match handle_event(&mut state, &evt) {
            RemoteEventOutcome::Ignore => continue,
            RemoteEventOutcome::Quit => return Ok(()),
            RemoteEventOutcome::Refresh => {
                state.loading = true;
                state.status_text = Some("refreshing…".to_string());
                terminal.draw(|f| render::render(f, f.area(), theme, &state))?;
                refresh(&mut state).await;
            }
            RemoteEventOutcome::OpenSelected => {
                if let Some(session) = state.sessions.get(state.cursor).cloned() {
                    // Hand off to the structured view. Local-only actions
                    // are out of scope by design; tmux PTYs, file edits,
                    // and the like aren't reachable on this machine.
                    let endpoint = state.endpoint.clone();
                    super::structured_view::run_for_endpoint(
                        terminal,
                        event_stream,
                        theme,
                        endpoint,
                        &session.id,
                    )
                    .await?;
                    // Use the shared helper, not `terminal.clear()`: the latter
                    // does an `ESC[6n` cursor read that races the live
                    // `EventStream` and can abort with "cursor position could
                    // not be read" (see `crate::tui::clear_terminal`).
                    crate::tui::clear_terminal(terminal)?;
                }
            }
            RemoteEventOutcome::Redraw => {}
        }
        terminal.draw(|f| render::render(f, f.area(), theme, &state))?;
    }
    Ok(())
}

async fn refresh(state: &mut RemoteHomeState) {
    state.loading = true;
    state.last_error = None;
    let client = match HttpClient::new(state.endpoint.clone()) {
        Ok(c) => c,
        Err(e) => {
            state.loading = false;
            state.last_error = Some(format!("http client init failed: {e}"));
            return;
        }
    };
    match client.list_sessions::<RemoteSession>().await {
        Ok(sessions) => {
            // Only structured view sessions are meaningful here: tmux sessions
            // can't be attached from another machine without SSH.
            let mut list: Vec<RemoteSession> = sessions
                .into_iter()
                .filter(|s| s.view == crate::session::View::Structured)
                .collect();
            list.sort_by(|a, b| a.title.cmp(&b.title));
            if state.cursor >= list.len() {
                state.cursor = list.len().saturating_sub(1);
            }
            state.sessions = list;
            state.status_text = Some(format!("{} session(s)", state.sessions.len()));
        }
        Err(e) => {
            state.last_error = Some(format!("{e}"));
            state.status_text = None;
        }
    }
    // Plugin row-column state rides along with the list rather than on its own
    // poll: this view has no ticker, so both refresh on open and on `r` and
    // never disagree about how stale they are. A plugin being down must not
    // replace the session list with an error page, so a failed fetch just
    // clears the cells; it is logged rather than silent, so a blank plugin
    // column is diagnosable.
    state.plugin_ui = match client.plugin_ui_state().await {
        Ok(snapshot) => snapshot,
        Err(e) => {
            tracing::debug!(target: "tui.remote_home", "plugin ui-state fetch failed: {e}");
            UiSnapshot::default()
        }
    };
    state.loading = false;
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::acp::client::discovery::{DaemonEndpoint, Source};
    use crossterm::event::{KeyEvent, KeyModifiers};

    fn dummy_state(count: usize) -> RemoteHomeState {
        let mut state = RemoteHomeState::new(DaemonEndpoint::new(
            "http://127.0.0.1:8080".to_string(),
            None,
            Source::Env,
        ));
        state.loading = false;
        state.sessions = (0..count)
            .map(|i| RemoteSession {
                id: format!("s{i}"),
                title: format!("Session {i}"),
                project_path: format!("/tmp/s{i}"),
                status: "idle".to_string(),
                view: crate::session::View::Structured,
            })
            .collect();
        state
    }

    #[test]
    fn move_cursor_wraps_and_handles_empty_list() {
        let mut empty = dummy_state(0);
        empty.move_cursor(1);
        assert_eq!(empty.cursor, 0);
        empty.move_cursor(-1);
        assert_eq!(empty.cursor, 0);

        let mut state = dummy_state(3);
        state.move_cursor(-1);
        assert_eq!(state.cursor, 2);
        state.move_cursor(1);
        assert_eq!(state.cursor, 0);
        state.move_cursor(2);
        assert_eq!(state.cursor, 2);
    }

    #[test]
    fn resize_event_triggers_redraw_and_release_is_ignored() {
        let mut state = dummy_state(2);
        assert_eq!(
            handle_event(&mut state, &CrosstermEvent::Resize(120, 40)),
            RemoteEventOutcome::Redraw
        );
        let release = KeyEvent {
            code: KeyCode::Char('q'),
            modifiers: KeyModifiers::NONE,
            kind: KeyEventKind::Release,
            state: crossterm::event::KeyEventState::NONE,
        };
        assert_eq!(
            handle_event(&mut state, &CrosstermEvent::Key(release)),
            RemoteEventOutcome::Ignore
        );
        assert_eq!(
            handle_event(
                &mut state,
                &CrosstermEvent::Key(KeyEvent::new(KeyCode::Char('j'), KeyModifiers::NONE))
            ),
            RemoteEventOutcome::Redraw
        );
        assert_eq!(state.cursor, 1);
    }
}
