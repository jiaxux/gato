//! Render of a structured view session, stacked top to bottom: transcript,
//! approval shelf, queue, composer, and a status line pinned at the bottom.
//! The slash and `@` mention pickers
//! float above the composer when open rather than taking a pane. Successful
//! tools collapse to target-aware summaries; running and failed tools use the
//! per-kind detail renderer. Image previews and syntax highlighting stay
//! deferred to the web structured view; press `o` from the transcript pane to
//! open it for full-fidelity inspection.

use std::borrow::Cow;
use std::collections::HashMap;
use std::hash::{Hash, Hasher};

use ratatui::layout::{Constraint, Direction, Layout, Rect};
use ratatui::style::{Color, Modifier, Style};
use ratatui::text::{Line, Span, Text};
use ratatui::widgets::{Block, BorderType, Borders, Clear, Padding, Paragraph};
use ratatui::Frame;
use similar::{ChangeTag, TextDiff};

use gato_plugin_api::UiSlot;

use ansi_to_tui::IntoText;

use super::input::Focus;
#[cfg(test)]
use super::reducer::ToolCallRow;
use super::reducer::{AcpTranscript, NoteKind, PendingApproval, ToolOutcome};
use super::state::{FileIndex, StructuredViewState, ViewLayout};
use crate::acp::session_paths::{relative_display_path, SessionPathRoots};
use crate::acp::state::{AvailableCommand, SessionUsage, ToolOutputBlock};
use crate::acp::transcript::{TranscriptRow, TranscriptRowKind};
use crate::tui::plugin_ui;
use crate::tui::styles::Theme;

/// Subset of theme palette colors that affect cached transcript / pane lines.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct ThemeKey {
    title: Color,
    text: Color,
    hint: Color,
    running: Color,
    waiting: Color,
    error: Color,
    dimmed: Color,
    accent: Color,
    diff_add: Color,
    diff_delete: Color,
}

impl ThemeKey {
    fn from_theme(theme: &Theme) -> Self {
        Self {
            title: theme.title,
            text: theme.text,
            hint: theme.hint,
            running: theme.running,
            waiting: theme.waiting,
            error: theme.error,
            dimmed: theme.dimmed,
            accent: theme.accent,
            diff_add: theme.diff_add,
            diff_delete: theme.diff_delete,
        }
    }
}

fn path_roots_fingerprint(path_roots: Option<&SessionPathRoots>) -> u64 {
    let mut hasher = std::collections::hash_map::DefaultHasher::new();
    match path_roots {
        None => 0u8.hash(&mut hasher),
        Some(roots) => {
            1u8.hash(&mut hasher);
            roots.id.hash(&mut hasher);
            roots.project_path.hash(&mut hasher);
            roots.main_repo_path.hash(&mut hasher);
            roots.workspace_repos.len().hash(&mut hasher);
            for repo in &roots.workspace_repos {
                repo.name.hash(&mut hasher);
                repo.source_path.hash(&mut hasher);
            }
        }
    }
    hasher.finish()
}

/// Cached parsed target + line-diff counts for one `ToolStart` row so
/// completed tools never re-run `serde_json::from_str` or `TextDiff::from_lines`.
#[derive(Debug, Clone)]
struct CachedToolMeta {
    content_rev: u64,
    raw_target: Option<String>,
    target_is_path: bool,
    diff_counts: (usize, usize),
}

#[derive(Debug, Default)]
struct CachedBlock {
    display_rev: u64,
    logical_lines: Vec<Line<'static>>,
    wrapped_width: u16,
    wrapped_lines: Vec<Line<'static>>,
    tool_meta: Option<CachedToolMeta>,
    uses_path_roots: bool,
}

/// Block-level logical + wrapped render cache for the transcript with
/// prefix-sum offsets so `render_transcript` slices only the visible viewport
/// and `EmbeddedView` selection/media helpers read cached lines in O(log B).
#[derive(Debug, Default)]
pub(crate) struct TranscriptRenderCache {
    blocks: Vec<CachedBlock>,
    /// Prefix sums of wrapped line counts (`len == blocks.len() + 1` once built).
    block_offsets: Vec<usize>,
    theme_key: Option<ThemeKey>,
    path_roots_fp: u64,
    wrapped_width: u16,
    structure_epoch: u64,
    last_transcript_version: u64,
    last_row_count: usize,
    indexed_mode: bool,
    generation: u64,
    #[cfg(test)]
    block_builds: usize,
    #[cfg(test)]
    block_wraps: usize,
}

/// Wrapped line cache for the modal plugin pane panel (#2467).
#[derive(Debug, Default)]
pub(crate) struct PaneRenderCache {
    plugin_ui_version: u64,
    entry_count: usize,
    revisions_fp: u64,
    theme_key: Option<ThemeKey>,
    logical_lines: Vec<Line<'static>>,
    wrapped_width: u16,
    wrapped_lines: Vec<Line<'static>>,
    #[cfg(test)]
    builds: usize,
    #[cfg(test)]
    wraps: usize,
}

fn empty_placeholder_line() -> Line<'static> {
    Line::from(Span::styled(
        "(no events yet, waiting for the agent…)",
        Style::default().add_modifier(Modifier::DIM),
    ))
}

impl TranscriptRenderCache {
    /// Ensure cached logical & wrapped lines are current for `(state, width)`.
    /// When `theme` is `None` (plain-text selection/media reads where styles
    /// don't matter), an already-warm cache for any theme is reused without
    /// restyling; a cold cache populates using `Theme::default()`.
    pub(crate) fn ensure_updated(
        &mut self,
        state: &StructuredViewState,
        theme: Option<&Theme>,
        width: u16,
    ) {
        let width = width.max(1);
        let transcript = &state.transcript;
        let path_roots = state.path_roots.as_ref();
        let path_roots_fp = path_roots_fingerprint(path_roots);
        let requested_theme_key = theme.map(ThemeKey::from_theme);

        if self.indexed_mode
            && transcript.is_indexed()
            && self.last_transcript_version == transcript.transcript_version()
            && self.last_row_count == transcript.server_rows.len()
            && self.structure_epoch == transcript.structure_epoch()
            && self.wrapped_width == width
            && self.path_roots_fp == path_roots_fp
            && self.theme_key.is_some()
            && (requested_theme_key.is_none() || self.theme_key == requested_theme_key)
        {
            return;
        }

        let fallback_theme;
        let effective_theme = match theme {
            Some(t) => t,
            None => {
                fallback_theme = Theme::default();
                &fallback_theme
            }
        };
        let effective_theme_key = ThemeKey::from_theme(effective_theme);

        if !transcript.is_indexed() {
            // Fallback for tests that assign `state.transcript.server_rows` directly
            // without going through the indexed reducer methods.
            let logical = transcript_lines(transcript, effective_theme, path_roots);
            let mut wrapped = Vec::with_capacity(logical.len());
            for line in &logical {
                wrap_line_ref_into(line, width, &mut wrapped);
            }
            let total = wrapped.len();
            self.blocks.clear();
            self.blocks.push(CachedBlock {
                display_rev: 0,
                logical_lines: logical,
                wrapped_width: width,
                wrapped_lines: wrapped,
                tool_meta: None,
                uses_path_roots: true,
            });
            self.block_offsets.clear();
            self.block_offsets.push(0);
            self.block_offsets.push(total);
            self.theme_key = Some(effective_theme_key);
            self.path_roots_fp = path_roots_fp;
            self.wrapped_width = width;
            self.indexed_mode = false;
            self.last_row_count = transcript.server_rows.len();
            self.generation = self.generation.wrapping_add(1);
            #[cfg(test)]
            {
                self.block_builds += 1;
                self.block_wraps += 1;
            }
            return;
        }

        let struct_reset =
            !self.indexed_mode || self.structure_epoch != transcript.structure_epoch();
        if struct_reset {
            self.blocks.clear();
            self.block_offsets.clear();
            self.indexed_mode = true;
            self.structure_epoch = transcript.structure_epoch();
        }

        let theme_changed = theme.is_some() && self.theme_key != Some(effective_theme_key);
        let roots_changed = self.path_roots_fp != path_roots_fp;
        let row_count = transcript.server_rows.len();
        let prev_block_count = self.blocks.len();
        if self.blocks.len() > row_count {
            self.blocks.truncate(row_count);
        } else if self.blocks.len() < row_count {
            self.blocks.resize_with(row_count, CachedBlock::default);
        }

        let mut earliest_dirty = if struct_reset || prev_block_count != row_count {
            prev_block_count.min(row_count)
        } else {
            row_count
        };
        let mut any_changed = struct_reset || prev_block_count != row_count;

        for i in 0..row_count {
            let row = &transcript.server_rows[i];
            let display_rev = transcript.row_display_revision(i);
            let block = &mut self.blocks[i];
            let is_fresh = block.display_rev == 0 && block.wrapped_width == 0;
            let needs_logical = is_fresh
                || block.display_rev != display_rev
                || theme_changed
                || (roots_changed && block.uses_path_roots);
            if needs_logical {
                let content_rev = transcript.row_content_revision(i);
                let (logical, uses_roots) = render_indexed_row(
                    row,
                    transcript,
                    effective_theme,
                    path_roots,
                    content_rev,
                    &mut block.tool_meta,
                );
                block.logical_lines = logical;
                block.uses_path_roots = uses_roots;
                block.display_rev = display_rev;
                block.wrapped_width = 0; // force re-wrap below
                #[cfg(test)]
                {
                    self.block_builds += 1;
                }
            }
            if block.wrapped_width != width {
                block.wrapped_lines.clear();
                block.wrapped_lines.reserve(block.logical_lines.len());
                for line in &block.logical_lines {
                    wrap_line_ref_into(line, width, &mut block.wrapped_lines);
                }
                block.wrapped_width = width;
                earliest_dirty = earliest_dirty.min(i);
                any_changed = true;
                #[cfg(test)]
                {
                    self.block_wraps += 1;
                }
            }
        }

        if self.block_offsets.len() != row_count + 1 {
            self.block_offsets.resize(row_count + 1, 0);
            earliest_dirty = earliest_dirty.min(prev_block_count.min(row_count));
            any_changed = true;
        }
        if earliest_dirty < row_count {
            let mut acc = self.block_offsets[earliest_dirty];
            for i in earliest_dirty..row_count {
                acc += self.blocks[i].wrapped_lines.len();
                self.block_offsets[i + 1] = acc;
            }
        }

        if theme.is_some() || self.theme_key.is_none() {
            self.theme_key = Some(effective_theme_key);
        }
        self.path_roots_fp = path_roots_fp;
        self.wrapped_width = width;
        self.last_transcript_version = transcript.transcript_version();
        self.last_row_count = row_count;
        if any_changed {
            self.generation = self.generation.wrapping_add(1);
        }
    }

    pub(crate) fn generation(&self) -> u64 {
        self.generation
    }

    fn raw_total_lines(&self) -> usize {
        self.block_offsets.last().copied().unwrap_or(0)
    }

    pub(crate) fn total_lines(&self) -> usize {
        let raw = self.raw_total_lines();
        if raw == 0 {
            1 // placeholder line when no transcript rows exist yet
        } else {
            raw
        }
    }

    /// Borrow one wrapped line by absolute index in O(log B).
    pub(crate) fn with_line_at<R>(
        &self,
        idx: usize,
        f: impl FnOnce(Option<&Line<'static>>) -> R,
    ) -> R {
        let raw = self.raw_total_lines();
        if raw == 0 {
            if idx == 0 {
                let placeholder = empty_placeholder_line();
                return f(Some(&placeholder));
            }
            return f(None);
        }
        if idx >= raw {
            return f(None);
        }
        let block_idx = self.block_offsets.partition_point(|&off| off <= idx) - 1;
        let local = idx - self.block_offsets[block_idx];
        f(self.blocks[block_idx].wrapped_lines.get(local))
    }

    /// Visit every wrapped line in `[start, end)` in O(log B + (end - start))
    /// without cloning lines.
    pub(crate) fn for_each_line_in_range(
        &self,
        start: usize,
        end: usize,
        mut f: impl FnMut(usize, &Line<'static>),
    ) {
        let raw = self.raw_total_lines();
        if raw == 0 {
            if start == 0 && end > 0 {
                let placeholder = empty_placeholder_line();
                f(0, &placeholder);
            }
            return;
        }
        let end = end.min(raw);
        if start >= end {
            return;
        }
        let mut block_idx = self.block_offsets.partition_point(|&off| off <= start) - 1;
        let mut abs = start;
        while abs < end && block_idx < self.blocks.len() {
            let block_start = self.block_offsets[block_idx];
            let lines = &self.blocks[block_idx].wrapped_lines;
            if !lines.is_empty() {
                let local_start = abs - block_start;
                let take = (end - abs).min(lines.len() - local_start);
                for offset in 0..take {
                    f(abs + offset, &lines[local_start + offset]);
                }
                abs += take;
            }
            block_idx += 1;
        }
    }

    /// Clone only the visible viewport slice `[start, end)` for `Paragraph`.
    pub(crate) fn slice_lines(&self, start: usize, end: usize) -> Vec<Line<'static>> {
        let mut out = Vec::with_capacity(end.saturating_sub(start));
        self.for_each_line_in_range(start, end, |_, line| out.push(line.clone()));
        out
    }

    /// Materialize all wrapped lines into a `Text<'static>`. Prefer
    /// `with_line_at` / `for_each_line_in_range` on hot paths.
    pub(crate) fn to_text(&self) -> Text<'static> {
        let total = self.total_lines();
        Text::from(self.slice_lines(0, total))
    }
}

/// Render the structured view into `area`. Convenience wrapper for unit tests;
/// production surfaces compute layout once and call [`render_with_layout`].
#[cfg(test)]
pub fn render(
    frame: &mut Frame,
    area: Rect,
    theme: &Theme,
    state: &StructuredViewState,
    active: bool,
) -> TranscriptGeometry {
    let layout = compute_layout(area, state);
    render_with_layout(frame, area, layout, theme, state, active)
}

/// Same as [`render`] using a `layout` the caller already computed and stashed
/// on `state.layout`, avoiding a redundant second `compute_layout` per frame.
pub(crate) fn render_with_layout(
    frame: &mut Frame,
    area: Rect,
    layout: ViewLayout,
    theme: &Theme,
    state: &StructuredViewState,
    active: bool,
) -> TranscriptGeometry {
    let geometry = render_transcript(frame, layout.transcript, theme, state, active);
    render_status(frame, layout.status, theme, state, active);
    if layout.approval.height > 0 {
        render_approval_shelf(frame, layout.approval, theme, state, active);
    }
    if layout.queue.height > 0 {
        render_queue(frame, layout.queue, theme, state);
    }
    render_composer(frame, layout.composer, theme, state, active);
    // Pickers float above the composer (the composer sits at the screen
    // bottom, so a dropdown below it would render off-screen). Drawn
    // last so they overlay the transcript's lower rows. The choice
    // picker (mode / answer) wins over the composer-driven pickers: it
    // owns the navigation keys while open, so it must own the pixels
    // too. Slash and `@` pickers are mutually exclusive; slash wins the
    // tie defensively.
    if let Some(picker) = &state.choice {
        render_choice_picker(frame, layout.composer, theme, picker);
    } else if matches!(state.focus, Focus::Composer) {
        if let Some(matches) = state.open_slash_matches() {
            render_slash_picker(frame, layout.composer, theme, state, &matches);
        } else if state.mention.is_some() {
            render_mention_picker(frame, layout.composer, theme, state);
        }
    }
    // The plugin pane panel is a modal overlay drawn over everything else when
    // open (#2467). The returned geometry still describes the transcript
    // underneath, which is what the caller's selection machinery expects; the
    // overlay is transient.
    //
    // A choice picker outranks it, for the same reason it outranks the composer
    // pickers: `dispatch` gives an open picker the navigation keys from any
    // focus, so whatever owns those keys must own the pixels. An elicitation
    // arriving while the pane is up, or a plugin link picker opened from this
    // focus, would otherwise take j/k/Enter/Esc behind an opaque overlay, and
    // the user's Esc would silently cancel the agent's question.
    if matches!(state.focus, Focus::Pane) && state.choice.is_none() {
        render_pane_panel(frame, area, theme, state);
    }
    geometry
}

/// Floating single-choice picker (permission mode, elicitation answer),
/// anchored above the composer like the slash picker. Rows window around
/// the selection on short terminals.
fn render_choice_picker(
    frame: &mut Frame,
    composer_area: Rect,
    theme: &Theme,
    picker: &super::state::ChoicePicker,
) {
    const CHOICE_PICKER_MAX_ROWS: usize = 8;
    let max_rows = (composer_area.y as usize)
        .saturating_sub(2)
        .min(CHOICE_PICKER_MAX_ROWS);
    if max_rows == 0 || picker.options.is_empty() {
        return;
    }
    let total = picker.options.len();
    let cap = max_rows.min(total).max(1);
    let selected = picker.selected.min(total - 1);
    let start = if selected >= cap {
        (selected - cap + 1).min(total.saturating_sub(cap))
    } else {
        0
    };
    let mut lines = Vec::with_capacity(cap);
    for (offset, (_, label)) in picker.options[start..(start + cap).min(total)]
        .iter()
        .enumerate()
    {
        let idx = start + offset;
        let marker = if idx == selected { "▶ " } else { "  " };
        lines.push(Line::from(Span::styled(
            format!("{marker}{label}"),
            if idx == selected {
                Style::default().add_modifier(Modifier::BOLD)
            } else {
                Style::default()
            },
        )));
    }
    let desired = lines.len() as u16 + 2;
    let y = composer_area.y.saturating_sub(desired);
    let area = Rect {
        x: composer_area.x,
        y,
        width: composer_area.width,
        height: composer_area.y - y,
    };
    if area.height < 3 {
        return;
    }
    let block = Block::default()
        .borders(Borders::ALL)
        .border_type(BorderType::Rounded)
        .padding(Padding::horizontal(1))
        .title(picker.title.clone())
        .border_style(Style::default().fg(theme.title));
    let inner = block.inner(area);
    frame.render_widget(Clear, area);
    frame.render_widget(block, area);
    frame.render_widget(Paragraph::new(lines), inner);
}

/// Split `area` into the view's vertical panes. Pure so the redraw path
/// can stash the result on state (`state.layout`) for mouse hit-testing
/// while `render` recomputes it per frame.
pub(super) fn compute_layout(area: Rect, state: &StructuredViewState) -> ViewLayout {
    let queue_height = queued_strip_height(state);
    let approval_height = u16::from(!state.transcript.pending_approvals.is_empty()) * 3;
    let chunks = Layout::default()
        .direction(Direction::Vertical)
        .constraints([
            Constraint::Min(5), // transcript
            Constraint::Length(approval_height),
            Constraint::Length(queue_height), // queued prompts strip (0 when empty)
            Constraint::Length(composer_height(state)),
            Constraint::Length(1), // status line
        ])
        .split(area);
    ViewLayout {
        transcript: chunks[0],
        approval: chunks[1],
        queue: chunks[2],
        composer: chunks[3],
        status: chunks[4],
    }
}

fn plugin_ui_revisions_fp(snapshot: &crate::plugin::ui_state::UiSnapshot) -> u64 {
    let mut hasher = std::collections::hash_map::DefaultHasher::new();
    snapshot.revisions.len().hash(&mut hasher);
    for (plugin_id, scopes) in &snapshot.revisions {
        plugin_id.hash(&mut hasher);
        scopes.len().hash(&mut hasher);
        for (scope, rev) in scopes {
            scope.hash(&mut hasher);
            rev.hash(&mut hasher);
        }
    }
    hasher.finish()
}

/// The plugin pane panel (#2467): a read-only overlay showing the open session's
/// `pane` entries. Anchored to the right half on a wide terminal, full width on
/// a narrow one. Pre-wrapped at the panel width and cached in
/// `state.pane_render_cache`, then viewport-sliced into `Paragraph`.
fn render_pane_panel(frame: &mut Frame, area: Rect, theme: &Theme, state: &StructuredViewState) {
    let panel = if area.width >= 100 {
        let half = area.width / 2;
        Rect {
            x: area.x + (area.width - half),
            y: area.y,
            width: half,
            height: area.height,
        }
    } else {
        area
    };
    let block = Block::default()
        .borders(Borders::ALL)
        .border_type(BorderType::Rounded)
        .padding(Padding::horizontal(1))
        .title(" Plugin pane ")
        // The status-line hint for this focus is right-aligned, which this
        // overlay covers in both geometries, so the way out has to be painted on
        // the overlay itself or it is not visible anywhere.
        .title_bottom(" Esc to close ")
        .border_style(Style::default().fg(theme.title));
    let inner = block.inner(panel);
    frame.render_widget(Clear, panel);
    frame.render_widget(block, panel);
    if inner.width == 0 || inner.height == 0 {
        return;
    }

    let theme_key = ThemeKey::from_theme(theme);
    let entry_count = state.plugin_ui.entries.len();
    let revisions_fp = plugin_ui_revisions_fp(&state.plugin_ui);
    let width = inner.width.max(1);
    let mut cache = state.pane_render_cache.borrow_mut();
    let logical_stale = cache.theme_key != Some(theme_key)
        || cache.plugin_ui_version != state.plugin_ui_version
        || cache.entry_count != entry_count
        || cache.revisions_fp != revisions_fp;
    if logical_stale {
        let mut lines = plugin_ui::pane_lines(&state.plugin_ui, &state.session_id, theme);
        // Host-wide HomePane entries (session-less) render in the same overlay,
        // after this session's panes.
        let home = plugin_ui::home_pane_lines(&state.plugin_ui, theme);
        if !home.is_empty() {
            if !lines.is_empty() {
                lines.push(Line::default());
            }
            lines.extend(home);
        }
        cache.logical_lines = lines;
        cache.theme_key = Some(theme_key);
        cache.plugin_ui_version = state.plugin_ui_version;
        cache.entry_count = entry_count;
        cache.revisions_fp = revisions_fp;
        cache.wrapped_width = 0;
        #[cfg(test)]
        {
            cache.builds += 1;
        }
    }
    if cache.logical_lines.is_empty() {
        cache.wrapped_lines.clear();
        cache.wrapped_width = width;
        frame.render_widget(
            Paragraph::new(Line::from(Span::styled(
                "No plugin pane for this session.",
                Style::default().fg(theme.dimmed),
            ))),
            inner,
        );
        return;
    }
    if cache.wrapped_width != width {
        cache.wrapped_lines.clear();
        let cap = cache.logical_lines.len();
        cache.wrapped_lines.reserve(cap);
        let PaneRenderCache {
            logical_lines,
            wrapped_lines,
            ..
        } = &mut *cache;
        for line in logical_lines.iter() {
            wrap_line_ref_into(line, width, wrapped_lines);
        }
        cache.wrapped_width = width;
        #[cfg(test)]
        {
            cache.wraps += 1;
        }
    }
    // Saturate like the transcript's row count: pane payloads run to 64 KB per
    // entry across up to 32 entries, so a narrow panel can wrap past 65535 rows,
    // and a bare `as u16` would truncate the total and pin the clamp near the
    // top of the content.
    let rows = cache.wrapped_lines.len().min(u16::MAX as usize) as u16;
    let max_scroll = rows.saturating_sub(inner.height);
    // Stash it so the next scroll step can resolve the bottom sentinel against
    // a concrete row instead of clamping `u16::MAX - delta` back to the bottom.
    state.last_pane_scroll_max.set(max_scroll);
    let offset = state.pane_scroll.min(max_scroll) as usize;
    let end = (offset + inner.height as usize).min(cache.wrapped_lines.len());
    let visible: Vec<Line<'static>> = cache.wrapped_lines[offset..end].to_vec();
    frame.render_widget(Paragraph::new(visible), inner);
}

/// The queue is a compact shelf rather than another boxed transcript. Recall
/// keeps the individual messages reachable without permanently spending rows.
fn queued_strip_height(state: &StructuredViewState) -> u16 {
    u16::from(!state.queue.is_empty())
}

fn render_queue(frame: &mut Frame, area: Rect, theme: &Theme, state: &StructuredViewState) {
    let line = Line::from(vec![
        Span::styled(
            format!(" Queued {} ", state.queue.len()),
            Style::default()
                .fg(theme.title)
                .add_modifier(Modifier::BOLD),
        ),
        Span::styled(
            "↑ edit latest · Ctrl+X clear · sends when ready",
            Style::default().fg(theme.hint),
        ),
    ]);
    frame.render_widget(Paragraph::new(line), area);
}

fn render_approval_shelf(
    frame: &mut Frame,
    area: Rect,
    theme: &Theme,
    state: &StructuredViewState,
    active: bool,
) {
    let Some(selected) = state.selected_approval.as_deref() else {
        return;
    };
    // Approvals are control state; the shelf renders the selected pending
    // request directly, since the transcript carries no approval row.
    let Some(row) = state
        .transcript
        .pending_approvals
        .iter()
        .find(|pending| pending.nonce == selected)
    else {
        return;
    };
    let position = state
        .transcript
        .pending_approvals
        .iter()
        .position(|pending| pending.nonce == selected)
        .unwrap_or_default()
        + 1;
    let total = state.transcript.pending_approvals.len();
    let accent = if row.destructive {
        theme.error
    } else {
        theme.waiting
    };
    let target = approval_target(row, state.path_roots.as_ref());
    let mut title = format!(" Approval {position}/{total} · {}", row.title);
    if !target.is_empty() {
        title.push_str(&format!(" · {target}"));
    }
    if row.destructive {
        title.push_str(" · destructive");
    }
    title.push(' ');
    let block = Block::default()
        .borders(Borders::ALL)
        .border_type(BorderType::Rounded)
        .padding(Padding::horizontal(1))
        .title(title)
        .border_style(Style::default().fg(accent));
    let inner = block.inner(area);
    frame.render_widget(block, area);
    let actions = approval_actions_line(theme, active);
    frame.render_widget(Paragraph::new(actions), inner);
}

fn approval_actions_line(theme: &Theme, active: bool) -> Line<'static> {
    if !active {
        return Line::from(Span::styled(
            "Enter to respond",
            Style::default().fg(theme.hint),
        ));
    }
    Line::from(vec![
        Span::styled(
            "a",
            Style::default()
                .fg(theme.running)
                .add_modifier(Modifier::BOLD),
        ),
        Span::styled(" allow once", Style::default().fg(theme.hint)),
        Span::styled("  ·  ", Style::default().fg(theme.border)),
        Span::styled(
            "A",
            Style::default()
                .fg(theme.running)
                .add_modifier(Modifier::BOLD),
        ),
        Span::styled(" always", Style::default().fg(theme.hint)),
        Span::styled("  ·  ", Style::default().fg(theme.border)),
        Span::styled(
            "d",
            Style::default()
                .fg(theme.error)
                .add_modifier(Modifier::BOLD),
        ),
        Span::styled(" deny", Style::default().fg(theme.hint)),
        Span::styled("  ·  ", Style::default().fg(theme.border)),
        Span::styled(
            "Esc",
            Style::default().fg(theme.hint).add_modifier(Modifier::BOLD),
        ),
        Span::styled(" stop", Style::default().fg(theme.hint)),
    ])
}

fn approval_target(row: &PendingApproval, path_roots: Option<&SessionPathRoots>) -> String {
    let args = parse_args_object(&row.args);
    match row.kind.as_str() {
        "edit" | "write" | "read" | "delete" | "move" => pick_str(args.as_ref(), PATH_KEYS)
            .map(|path| relative_display_path(path, path_roots))
            .unwrap_or_default(),
        "execute" => pick_str(args.as_ref(), CMD_KEYS)
            .and_then(|command| command.lines().next())
            .unwrap_or_default()
            .to_string(),
        _ => String::new(),
    }
}

/// Most picker rows visible at once before the list windows around the
/// selection. Keeps the popup from eating the whole transcript when the
/// daemon advertises a long command list.
const SLASH_PICKER_MAX_ROWS: usize = 8;

fn render_slash_picker(
    frame: &mut Frame,
    composer_area: Rect,
    theme: &Theme,
    state: &StructuredViewState,
    matches: &[&AvailableCommand],
) {
    if matches.is_empty() {
        return;
    }
    // Cap the visible rows to the space above the composer (minus the 2
    // border rows) before windowing, so on a short terminal the window
    // can't hand back more rows than will paint and hide the selection
    // at the bottom. width matches the composer so the popup lines up
    // with the input it completes.
    let max_rows = (composer_area.y as usize)
        .saturating_sub(2)
        .min(SLASH_PICKER_MAX_ROWS);
    if max_rows == 0 {
        return;
    }
    let lines = picker_lines(matches, state.slash_selected, max_rows);
    let desired = lines.len() as u16 + 2;
    // Anchor the popup's bottom edge to the composer's top edge, growing
    // upward. max_rows already guarantees the list fits above the
    // composer, so the height below won't truncate the windowed rows.
    let y = composer_area.y.saturating_sub(desired);
    let area = Rect {
        x: composer_area.x,
        y,
        width: composer_area.width,
        height: composer_area.y - y,
    };
    if area.height < 3 {
        return;
    }
    let block = Block::default()
        .borders(Borders::ALL)
        .border_type(BorderType::Rounded)
        .padding(Padding::horizontal(1))
        .title(" Commands (↑/↓ or Ctrl+n/p · Enter/Tab select · Esc dismiss) ")
        .border_style(Style::default().fg(theme.title));
    let inner = block.inner(area);
    frame.render_widget(Clear, area);
    frame.render_widget(block, area);
    frame.render_widget(Paragraph::new(lines), inner);
}

/// Build the picker's visible rows, windowed around `selected` so a
/// selection past the visible cap still shows. Each row is
/// `▶ /name  description`, with the marker only on the selected row.
fn picker_lines<'a>(
    matches: &[&'a crate::acp::state::AvailableCommand],
    selected: usize,
    max_rows: usize,
) -> Vec<Line<'a>> {
    let total = matches.len();
    let cap = max_rows.min(total).max(1);
    // Slide the window so `selected` stays inside [start, start+cap).
    let start = if selected >= cap {
        (selected - cap + 1).min(total.saturating_sub(cap))
    } else {
        0
    };
    let mut out = Vec::with_capacity(cap);
    for (offset, cmd) in matches[start..(start + cap).min(total)].iter().enumerate() {
        let idx = start + offset;
        let is_sel = idx == selected;
        let marker = if is_sel { "▶ " } else { "  " };
        let mut spans = vec![Span::styled(
            format!("{marker}/{}", cmd.name),
            if is_sel {
                Style::default().add_modifier(Modifier::BOLD)
            } else {
                Style::default()
            },
        )];
        if !cmd.description.is_empty() {
            spans.push(Span::styled(
                format!("  {}", cmd.description),
                Style::default().add_modifier(Modifier::DIM),
            ));
        }
        out.push(Line::from(spans));
    }
    out
}

/// Most `@`-mention rows visible at once before the list windows around
/// the selection.
const MENTION_PICKER_MAX_ROWS: usize = 8;

/// Floating `@`-mention picker, anchored above the composer like the
/// slash picker. Shows a loading / error / empty placeholder when the
/// file index is not ready or nothing matches, otherwise the windowed
/// list of matching paths.
fn render_mention_picker(
    frame: &mut Frame,
    composer_area: Rect,
    theme: &Theme,
    state: &StructuredViewState,
) {
    let selected = state.mention.as_ref().map(|s| s.selected).unwrap_or(0);
    let mut lines: Vec<Line> = Vec::new();
    let mut truncated_note = false;
    match &state.file_index {
        FileIndex::Unloaded | FileIndex::Loading => {
            lines.push(Line::from(Span::styled(
                "  loading files…",
                Style::default().add_modifier(Modifier::DIM),
            )));
        }
        FileIndex::Failed(err) => {
            lines.push(Line::from(Span::styled(
                format!("  file list unavailable: {err}"),
                Style::default().fg(theme.error),
            )));
        }
        FileIndex::Loaded { files, truncated } => {
            let max_rows = (composer_area.y as usize)
                .saturating_sub(2)
                .min(MENTION_PICKER_MAX_ROWS);
            let mut should_return = false;
            super::with_filtered_mention_indices(state, |indices| {
                if indices.is_empty() {
                    lines.push(Line::from(Span::styled(
                        "  no matching files",
                        Style::default().add_modifier(Modifier::DIM),
                    )));
                } else if max_rows == 0 {
                    should_return = true;
                } else {
                    let total = indices.len();
                    let cap = max_rows.min(total).max(1);
                    let start = if selected >= cap {
                        (selected - cap + 1).min(total.saturating_sub(cap))
                    } else {
                        0
                    };
                    for (offset, &file_idx) in
                        indices[start..(start + cap).min(total)].iter().enumerate()
                    {
                        let Some(entry) = files.get(file_idx) else {
                            continue;
                        };
                        let idx = start + offset;
                        let marker = if idx == selected { "▶ " } else { "  " };
                        lines.push(Line::from(Span::styled(
                            format!("{marker}{}", entry.path),
                            if idx == selected {
                                Style::default().add_modifier(Modifier::BOLD)
                            } else {
                                Style::default()
                            },
                        )));
                    }
                    truncated_note = *truncated;
                }
            });
            if should_return {
                return;
            }
        }
    }
    if truncated_note {
        lines.push(Line::from(Span::styled(
            "  (workspace over 5000 files; list capped)",
            Style::default().add_modifier(Modifier::DIM),
        )));
    }

    // Anchor the popup's bottom edge to the composer's top edge, growing
    // upward, exactly like the slash picker.
    let desired = lines.len() as u16 + 2;
    let y = composer_area.y.saturating_sub(desired);
    let area = Rect {
        x: composer_area.x,
        y,
        width: composer_area.width,
        height: composer_area.y - y,
    };
    if area.height < 3 {
        return;
    }
    let block = Block::default()
        .borders(Borders::ALL)
        .border_type(BorderType::Rounded)
        .padding(Padding::horizontal(1))
        .title(" Files (↑/↓ or Ctrl+n/p · Enter/Tab insert · Esc close) ")
        .border_style(Style::default().fg(theme.title));
    let inner = block.inner(area);
    frame.render_widget(Clear, area);
    frame.render_widget(block, area);
    frame.render_widget(Paragraph::new(lines), inner);
}

/// One separator row above the terminal-native prompt rail.
const COMPOSER_CHROME_ROWS: u16 = 1;
/// Maximum content rows the composer is allowed to take before the
/// transcript starts losing space. Multi-line prompts beyond this
/// scroll inside the textarea instead of growing the pane.
const COMPOSER_MAX_CONTENT_ROWS: u16 = 6;

fn composer_height(state: &StructuredViewState) -> u16 {
    // Composer is two rows tall by default: one separator and one prompt
    // row. Multi-line prompts grow up to the content cap, then scroll
    // inside the textarea instead of squeezing the transcript.
    let lines = state.composer.lines().len().max(1) as u16;
    lines.clamp(1, COMPOSER_MAX_CONTENT_ROWS) + COMPOSER_CHROME_ROWS
}

fn render_transcript(
    frame: &mut Frame,
    area: Rect,
    theme: &Theme,
    state: &StructuredViewState,
    active: bool,
) -> TranscriptGeometry {
    let friendly_title = state
        .transcript
        .session_title
        .as_deref()
        .filter(|title| !title.trim().is_empty())
        .unwrap_or(&state.session_id);
    let body = if active && area.width >= 28 && area.height >= 8 {
        let card_width = metadata_card_width(state, friendly_title, area.width);
        let card_area = Rect {
            width: card_width,
            height: 6,
            ..area
        };
        render_metadata_card(frame, card_area, theme, state, friendly_title);
        Rect {
            y: area.y.saturating_add(7),
            height: area.height.saturating_sub(7),
            ..area
        }
    } else {
        let mut identity = vec![Span::styled(
            if active { "● " } else { "○ " },
            Style::default().fg(if active { theme.running } else { theme.hint }),
        )];
        identity.push(Span::styled(
            friendly_title.to_string(),
            Style::default()
                .fg(if active { theme.title } else { theme.hint })
                .add_modifier(Modifier::BOLD),
        ));
        if let Some(agent) = state.transcript.agent_name.as_deref() {
            identity.push(Span::styled(
                format!(" · {agent}"),
                Style::default().fg(theme.hint),
            ));
        }
        frame.render_widget(Paragraph::new(Line::from(identity)), area);
        Rect {
            y: area.y.saturating_add(2),
            height: area.height.saturating_sub(2),
            ..area
        }
    };

    let (plan_area, text_area) = if state.transcript.current_plan.is_empty() || body.height < 2 {
        (Rect::default(), body)
    } else {
        let chunks = Layout::vertical([Constraint::Length(1), Constraint::Min(1)]).split(body);
        (chunks[0], chunks[1])
    };
    if plan_area.height > 0 {
        frame.render_widget(
            Paragraph::new(plan_summary_line(&state.transcript.current_plan, theme)),
            plan_area,
        );
    }

    let mut cache = state.render_cache.borrow_mut();
    cache.ensure_updated(state, Some(theme), text_area.width);
    // The lines are pre-wrapped at the render width, so visual rows ARE
    // logical rows: the scroll clamp is exact (no wrap estimation), and
    // the same geometry serves the home view's drag-select machinery.
    let total = cache.total_lines();
    let max = total.saturating_sub(text_area.height as usize);
    // Record the concrete max so a wheel/PageUp step can resolve the
    // stick-to-bottom sentinel before moving (see `apply_scroll`).
    state.last_scroll_max.set(max);
    let first = state.scroll_offset.min(max);
    let end = (first + text_area.height as usize).min(total);
    let visible = cache.slice_lines(first, end);
    let para = Paragraph::new(visible);
    frame.render_widget(para, text_area);
    TranscriptGeometry {
        text_area,
        first_line: first,
        total_lines: total,
    }
}

const METADATA_CARD_MAX_WIDTH: u16 = 72;

fn metadata_card_width(
    state: &StructuredViewState,
    friendly_title: &str,
    available_width: u16,
) -> u16 {
    use unicode_width::UnicodeWidthStr;

    let agent = state.transcript.agent_name.as_deref().unwrap_or("agent");
    let directory = state
        .path_roots
        .as_ref()
        .map(|roots| roots.project_path.as_str())
        .unwrap_or("loading…");
    let mode = state
        .transcript
        .current_mode
        .as_deref()
        .unwrap_or("default");
    let widest = [
        format!(
            "❯ Agent of Empires · {agent} (v{})",
            env!("CARGO_PKG_VERSION")
        ),
        format!("session:     {friendly_title}"),
        format!("directory:   {directory}"),
        format!("permissions: {mode}"),
    ]
    .into_iter()
    .map(|line| UnicodeWidthStr::width(line.as_str()))
    .max()
    .unwrap_or_default() as u16;
    widest
        .saturating_add(4)
        .clamp(36, METADATA_CARD_MAX_WIDTH)
        .min(available_width)
}

fn render_metadata_card(
    frame: &mut Frame,
    area: Rect,
    theme: &Theme,
    state: &StructuredViewState,
    friendly_title: &str,
) {
    let inner_width = area.width.saturating_sub(4) as usize;
    let agent = state.transcript.agent_name.as_deref().unwrap_or("agent");
    let directory = state
        .path_roots
        .as_ref()
        .map(|roots| roots.project_path.as_str())
        .unwrap_or("loading…");
    let mode = state
        .transcript
        .current_mode
        .as_deref()
        .unwrap_or("default");
    let lines = vec![
        Line::from(vec![
            Span::styled("❯ ", Style::default().fg(theme.title)),
            Span::styled(
                fit_display(
                    &format!(
                        "Agent of Empires · {agent} (v{})",
                        env!("CARGO_PKG_VERSION")
                    ),
                    inner_width.saturating_sub(2),
                ),
                Style::default().fg(theme.text).add_modifier(Modifier::BOLD),
            ),
        ]),
        metadata_line("session:", friendly_title, theme, inner_width),
        metadata_line("directory:", directory, theme, inner_width),
        metadata_line("permissions:", mode, theme, inner_width),
    ];
    let block = Block::default()
        .borders(Borders::ALL)
        .border_type(BorderType::Rounded)
        .padding(Padding::horizontal(1))
        .border_style(Style::default().fg(theme.border));
    let inner = block.inner(area);
    frame.render_widget(block, area);
    frame.render_widget(Paragraph::new(lines), inner);
}

fn metadata_line(
    label: &'static str,
    value: &str,
    theme: &Theme,
    available_width: usize,
) -> Line<'static> {
    const LABEL_WIDTH: usize = 13;
    Line::from(vec![
        Span::styled(
            format!("{label:<LABEL_WIDTH$}"),
            Style::default().fg(theme.hint),
        ),
        Span::styled(
            fit_display(value, available_width.saturating_sub(LABEL_WIDTH)),
            Style::default().fg(theme.text),
        ),
    ])
}

fn fit_display(value: &str, max_width: usize) -> String {
    use unicode_width::{UnicodeWidthChar, UnicodeWidthStr};

    if UnicodeWidthStr::width(value) <= max_width {
        return value.to_string();
    }
    if max_width == 0 {
        return String::new();
    }
    let mut out = String::new();
    let mut width = 0usize;
    for ch in value.chars() {
        let ch_width = ch.width().unwrap_or_default();
        if width.saturating_add(ch_width).saturating_add(1) > max_width {
            break;
        }
        out.push(ch);
        width += ch_width;
    }
    out.push('…');
    out
}

/// Where the transcript text landed in the last render: the inner text
/// rect (borders stripped), the absolute index of the top visible row,
/// and the total wrapped row count. The home view feeds this into its
/// preview drag-select machinery so selection coordinates line up with
/// the painted cells.
#[derive(Debug, Clone, Copy)]
pub struct TranscriptGeometry {
    pub text_area: Rect,
    pub first_line: usize,
    pub total_lines: usize,
}

/// Build the transcript as pre-wrapped lines at `width` columns via the
/// block-level render cache. When `theme` is `None` (plain-text selection /
/// media extraction), an already-warm cache for any theme is reused directly.
pub(crate) fn wrapped_transcript(
    state: &StructuredViewState,
    theme: Option<&Theme>,
    width: u16,
) -> Text<'static> {
    let mut cache = state.render_cache.borrow_mut();
    cache.ensure_updated(state, theme, width);
    cache.to_text()
}

fn plan_summary_line(plan: &[super::reducer::PlanLine], theme: &Theme) -> Line<'static> {
    use crate::acp::state::PlanStepStatus;

    let done = plan
        .iter()
        .filter(|step| {
            matches!(
                step.status,
                PlanStepStatus::Done | PlanStepStatus::Cancelled
            )
        })
        .count();
    let current = plan
        .iter()
        .find(|step| matches!(step.status, PlanStepStatus::InProgress))
        .or_else(|| {
            plan.iter()
                .find(|step| matches!(step.status, PlanStepStatus::Pending))
        });
    let complete = done == plan.len();
    let marker = if complete { "✓" } else { "◐" };
    let color = if complete { theme.running } else { theme.title };
    let mut spans = vec![Span::styled(
        format!(" {marker} Plan · {done}/{}", plan.len()),
        Style::default().fg(color).add_modifier(Modifier::BOLD),
    )];
    if let Some(step) = current {
        spans.push(Span::styled(
            format!(" · {}", step.title),
            Style::default().fg(theme.hint),
        ));
    } else if complete {
        spans.push(Span::styled(" · complete", Style::default().fg(theme.hint)));
    }
    Line::from(spans)
}

/// Emit a sub-slice `[from, to)` across `spans` as one styled `Line<'static>`,
/// copying only contiguous byte substrings per span (zero char-by-char
/// flattening).
fn emit_span_slice(
    spans: &[Span<'static>],
    line_style: Style,
    from: (usize, usize),
    to: (usize, usize),
    out: &mut Vec<Line<'static>>,
) {
    let mut row_spans: Vec<Span<'static>> = Vec::new();
    let (mut s_idx, mut b_start) = from;
    let (end_s, end_b) = to;
    while s_idx < spans.len() && (s_idx < end_s || (s_idx == end_s && b_start < end_b)) {
        let content = spans[s_idx].content.as_ref();
        let b_end = if s_idx == end_s {
            end_b.min(content.len())
        } else {
            content.len()
        };
        if b_start < b_end {
            let slice = &content[b_start..b_end];
            let style = spans[s_idx].style;
            match row_spans.last_mut() {
                Some(last) if last.style == style => last.content.to_mut().push_str(slice),
                _ => row_spans.push(Span::styled(slice.to_string(), style)),
            }
        }
        s_idx += 1;
        b_start = 0;
    }
    let mut line = Line::from(row_spans);
    line.style = line_style;
    out.push(line);
}

/// Word-wrap one styled line by reference into rows of at most `width`
/// columns, preserving span styles. Fast-paths lines that already fit within
/// `width`; wraps longer lines by slicing spans directly at byte offsets
/// without flattening every character to `Vec<(char, Style)>`. Breaks at the
/// last space when one exists in the current row, hard-breaks otherwise.
fn wrap_line_ref_into(line: &Line<'static>, width: u16, out: &mut Vec<Line<'static>>) {
    use unicode_width::UnicodeWidthChar;

    let width = width.max(1) as usize;
    if line.width() <= width {
        out.push(line.clone());
        return;
    }

    let spans = &line.spans;
    let line_style = line.style;
    let mut row_start = (0usize, 0usize);
    let mut row_width = 0usize;
    let mut row_chars = 0usize;
    // `(space_pos, after_space_pos, width_through_space, chars_through_space)`
    let mut last_space: Option<((usize, usize), (usize, usize), usize, usize)> = None;

    for (s_idx, span) in spans.iter().enumerate() {
        let content = span.content.as_ref();
        for (byte_idx, c) in content.char_indices() {
            let cw = c.width().unwrap_or(0);
            let cur_pos = (s_idx, byte_idx);
            let next_pos = (s_idx, byte_idx + c.len_utf8());
            if row_width + cw > width && row_chars > 0 {
                if let Some((sp_pos, after_sp, w_through, c_through)) = last_space {
                    // Break at the space: it ends the current row (and is
                    // dropped, like a terminal word wrap); the tail carries
                    // into the next row.
                    emit_span_slice(spans, line_style, row_start, sp_pos, out);
                    row_start = after_sp;
                    row_width -= w_through;
                    row_chars -= c_through;
                    last_space = None;
                    // If a wide character still doesn't fit after the carried
                    // tail, hard-break the tail before placing it.
                    if row_width + cw > width && row_chars > 0 {
                        emit_span_slice(spans, line_style, row_start, cur_pos, out);
                        row_start = cur_pos;
                        row_width = 0;
                        row_chars = 0;
                    }
                } else {
                    emit_span_slice(spans, line_style, row_start, cur_pos, out);
                    row_start = cur_pos;
                    row_width = 0;
                    row_chars = 0;
                    last_space = None;
                }
            }
            row_chars += 1;
            row_width += cw;
            if c == ' ' {
                last_space = Some((cur_pos, next_pos, row_width, row_chars));
            }
        }
    }
    let end_pos = (spans.len(), 0);
    emit_span_slice(spans, line_style, row_start, end_pos, out);
}

#[cfg(test)]
fn wrap_line_into(line: Line<'static>, width: u16, out: &mut Vec<Line<'static>>) {
    let width_usize = width.max(1) as usize;
    if line.width() <= width_usize {
        out.push(line);
        return;
    }
    wrap_line_ref_into(&line, width, out);
}

fn render_status(
    frame: &mut Frame,
    area: Rect,
    theme: &Theme,
    state: &StructuredViewState,
    active: bool,
) {
    let mut spans: Vec<Span> = Vec::new();
    if let Some(toast) = &state.toast {
        let color = match toast.kind {
            super::state::ToastKind::Info => theme.title,
            super::state::ToastKind::Error => theme.error,
        };
        spans.push(Span::styled(
            format!(" {} ", toast.text),
            Style::default().fg(color).add_modifier(Modifier::BOLD),
        ));
    }
    spans.push(Span::styled(
        format!(" {} ", state.session_id),
        Style::default().fg(theme.accent),
    ));
    if let Some(roots) = state.path_roots.as_ref() {
        spans.push(Span::styled(
            format!("· {} ", roots.project_path),
            Style::default().fg(theme.branch),
        ));
    }
    if let Some(agent) = state.transcript.agent_name.as_deref() {
        spans.push(Span::styled(
            format!("· {agent} "),
            Style::default().fg(theme.hint),
        ));
    }
    if let Some(mode) = state.transcript.current_mode.as_deref() {
        spans.push(Span::styled(
            format!("· {mode} "),
            Style::default().fg(theme.title),
        ));
    }
    if state.transcript.turn_active {
        let banner = state.transcript.status_text.as_deref().unwrap_or("working");
        spans.push(Span::styled(
            format!("· ● {banner} "),
            Style::default().fg(theme.running),
        ));
    } else if state.ws.is_none() {
        spans.push(Span::styled(
            "· ○ Disconnected ",
            Style::default().fg(theme.error),
        ));
    } else {
        spans.push(Span::styled(
            "· ● Ready ",
            Style::default().fg(theme.running),
        ));
    }
    if state.transcript.context_primer_pending() {
        spans.push(Span::styled(
            " context lost; next prompt re-primes ",
            Style::default().fg(theme.error),
        ));
    }
    if state.transcript.lagged {
        spans.push(Span::styled(
            " broadcast lagged; refetching ",
            Style::default().fg(theme.error),
        ));
    }
    if compaction_reminder_due(state) {
        spans.push(Span::styled(
            " context filling; /compact ",
            Style::default().fg(theme.error),
        ));
    }
    if state.scroll_offset != usize::MAX {
        spans.push(Span::styled(
            " · G latest ",
            Style::default().fg(theme.hint),
        ));
    }
    // Plugin host-rendered slots (#2402): global status-bar segments and this
    // session's detail badges, tone-colored. Icons / tooltips / hrefs have no
    // terminal surface and are dropped; malformed entries are skipped.
    for entry in plugin_ui::global_entries(&state.plugin_ui, UiSlot::StatusBar).chain(
        plugin_ui::session_entries(&state.plugin_ui, UiSlot::DetailBadge, &state.session_id),
    ) {
        if let Some(text) = plugin_ui::entry_text(entry) {
            spans.push(Span::styled(
                format!(" {text} "),
                plugin_ui::tone_style(plugin_ui::entry_tone(entry), theme),
            ));
        }
    }
    // Context-window token meter, mirroring the web composer's usage
    // chip (`formatTokens` / `formatCost` in Composer.tsx). Rendered
    // right-aligned in its own reserved slice so a long help hint or
    // banner can't push it off-screen.
    let mut left_area = area;
    if let Some(usage) = &state.transcript.usage {
        let text = format!(" {} ", format_usage(usage));
        let width = text.chars().count() as u16;
        if area.width > width {
            let pct = usage_percent(usage);
            let color = if pct >= USAGE_WARN_PERCENT {
                theme.error
            } else {
                theme.hint
            };
            let meter_area = Rect {
                x: area.x + area.width - width,
                y: area.y,
                width,
                height: area.height,
            };
            left_area.width = area.width - width;
            frame.render_widget(
                Paragraph::new(Line::from(Span::styled(text, Style::default().fg(color)))),
                meter_area,
            );
        }
    }
    let hint = if active {
        help_hint(state.focus)
    } else {
        " Enter reply · wheel history "
    };
    let hint_width = hint.chars().count() as u16;
    if left_area.width > hint_width.saturating_add(24) {
        let hint_area = Rect {
            x: left_area.x + left_area.width - hint_width,
            y: left_area.y,
            width: hint_width,
            height: left_area.height,
        };
        left_area.width -= hint_width;
        frame.render_widget(
            Paragraph::new(Line::from(Span::styled(
                hint,
                Style::default().fg(theme.hint),
            ))),
            hint_area,
        );
    }
    let para = Paragraph::new(Line::from(spans));
    frame.render_widget(para, left_area);
}

/// Context fill percentage at which the token meter turns alarm-colored.
const USAGE_WARN_PERCENT: u64 = 90;

/// Rounded context-fill percentage; 0 when the agent reported no window
/// size (avoids a divide-by-zero on a malformed snapshot). Capped at
/// 100: some agents report `used > size` transiently (e.g. before a
/// compaction lands), and "105%" reads as a rendering bug (#2927). The
/// web composer caps identically.
fn usage_percent(usage: &SessionUsage) -> u64 {
    if usage.size == 0 {
        return 0;
    }
    (((usage.used as f64 / usage.size as f64) * 100.0).round() as u64).min(100)
}

/// Whether the status line should nudge the user toward `/compact`: the
/// daemon has the reminder on, a usage snapshot has arrived, and it is at
/// or past the configured percentage. Suppressed while a compaction is
/// already running, since the nudge would be telling the user to do the
/// thing they are waiting on. Unlike the web banner this is advisory: it
/// has no dismiss key and clears itself when the next snapshot lands
/// under the threshold. See #3253.
fn compaction_reminder_due(state: &StructuredViewState) -> bool {
    let Some(threshold) = state.compaction_reminder_percent else {
        return false;
    };
    if state.transcript.compacting {
        return false;
    }
    state
        .transcript
        .usage
        .as_ref()
        .is_some_and(|usage| usage.size > 0 && usage_percent(usage) >= u64::from(threshold))
}

/// `12.3k/200k (6%) · $0.42`-style usage summary, matching the web
/// composer's number formatting so the two surfaces read the same.
fn format_usage(usage: &SessionUsage) -> String {
    let mut out = format!(
        "{}/{} ({}%)",
        format_tokens(usage.used),
        format_tokens(usage.size),
        usage_percent(usage)
    );
    if let Some(cost) = &usage.cost {
        let precision = if cost.amount < 1.0 { 4 } else { 2 };
        if cost.currency == "USD" {
            out.push_str(&format!(" · ${:.precision$}", cost.amount));
        } else {
            out.push_str(&format!(" · {:.precision$} {}", cost.amount, cost.currency));
        }
    }
    out
}

/// Compact token count: `842`, `12.3k`, `1.25M`. Mirrors the web
/// `formatTokens` thresholds.
fn format_tokens(n: u64) -> String {
    if n < 1_000 {
        n.to_string()
    } else if n < 1_000_000 {
        let precision = usize::from(n < 10_000);
        format!("{:.precision$}k", n as f64 / 1_000.0)
    } else {
        let precision = if n < 10_000_000 { 2 } else { 1 };
        format!("{:.precision$}M", n as f64 / 1_000_000.0)
    }
}

fn render_composer(
    frame: &mut Frame,
    area: Rect,
    theme: &Theme,
    state: &StructuredViewState,
    active: bool,
) {
    // Leave one open spacer row above the input. Recall / inactive state can
    // use it for context without drawing a divider across the terminal.
    let context: String = if let Some(recall) = &state.recall {
        let total = state.queue.len();
        let pos = total.saturating_sub(recall.index);
        format!(
            "Editing queued message {pos} of {total} (Enter=save, Esc=restore draft, ↑/↓=browse)"
        )
    } else if active {
        String::new()
    } else {
        "Press Enter to reply".to_string()
    };
    let chrome_rows = COMPOSER_CHROME_ROWS.min(area.height);
    if !context.is_empty() && chrome_rows > 0 {
        frame.render_widget(
            Paragraph::new(Line::from(Span::styled(
                context,
                Style::default().fg(if state.recall.is_some() {
                    theme.title
                } else {
                    theme.hint
                }),
            ))),
            Rect {
                height: chrome_rows,
                ..area
            },
        );
    }
    let inner = Rect {
        y: area.y.saturating_add(chrome_rows),
        height: area.height.saturating_sub(chrome_rows),
        ..area
    };
    let prompt_width = inner.width.min(2);
    let prompt_area = Rect {
        width: prompt_width,
        ..inner
    };
    let input_area = Rect {
        x: inner.x.saturating_add(prompt_width),
        width: inner.width.saturating_sub(prompt_width),
        ..inner
    };
    let prompt_color = if state.recall.is_some() {
        theme.waiting
    } else if active {
        theme.title
    } else {
        theme.hint
    };
    frame.render_widget(
        Paragraph::new(Line::from(Span::styled(
            "› ",
            Style::default()
                .fg(prompt_color)
                .add_modifier(Modifier::BOLD),
        ))),
        prompt_area,
    );
    if input_area.width > 0 {
        frame.render_widget(&state.composer, input_area);
    }
    // Only show the caret when the view is active: a preview must not
    // plant a blinking cursor in a box the keyboard isn't routed to.
    if active
        && matches!(state.focus, Focus::Composer)
        && input_area.width > 0
        && input_area.height > 0
    {
        let cursor = state.composer.screen_cursor();
        let max_x = input_area
            .x
            .saturating_add(input_area.width.saturating_sub(1));
        let max_y = input_area
            .y
            .saturating_add(input_area.height.saturating_sub(1));
        let cursor_x = input_area.x.saturating_add(cursor.col as u16).min(max_x);
        let cursor_y = input_area.y.saturating_add(cursor.row as u16).min(max_y);
        frame.set_cursor_position((cursor_x, cursor_y));
    }
}

/// User turns use the same open chevron gutter as Codex: one marker on the
/// first line, continuation indentation on subsequent lines, and no filled
/// background that would turn the message into a card.
fn user_message_lines(text: &str, theme: &Theme) -> Vec<Line<'static>> {
    text.split('\n')
        .enumerate()
        .map(|(index, line)| {
            Line::from(vec![
                Span::styled(
                    if index == 0 { "› " } else { "  " },
                    Style::default()
                        .fg(theme.title)
                        .add_modifier(Modifier::BOLD),
                ),
                Span::styled(line.to_string(), Style::default().fg(theme.text)),
            ])
        })
        .collect()
}

fn agent_message_lines(text: &str, theme: &Theme) -> Vec<Line<'static>> {
    render_agent_message_lines(text)
        .into_iter()
        .enumerate()
        .map(|(index, mut line)| {
            line.spans.insert(
                0,
                Span::styled(
                    if index == 0 { "• " } else { "  " },
                    Style::default().fg(theme.hint),
                ),
            );
            line
        })
        .collect()
}

/// Render an agent message as markdown-styled transcript lines.
///
/// We parse the message with the shared native TUI Markdown renderer. This strips the
/// raw `#`/`**`/backtick/fence markers and styles content with modifiers
/// only (BOLD/ITALIC/DIM), so the output tracks the app theme rather than
/// carrying hardcoded colors. The agent's reply is rendered as plain
/// body text with no speaker label, the way a native agent prints its
/// response; the user's turns are what stand out through their chevron gutter, not the
/// agent's. Empty or marker-only input falls back to a bare `…`.
fn render_agent_message_lines(text: &str) -> Vec<Line<'static>> {
    if text.trim().is_empty() {
        return vec![Line::from("…".to_string())];
    }
    let body = crate::tui::markdown::render(text);
    if body.is_empty() {
        return vec![Line::from("…".to_string())];
    }
    body
}

/// Render a single indexed row into its cached logical lines (including the
/// trailing blank separator), returning `(lines, uses_path_roots)`.
fn render_indexed_row(
    row: &TranscriptRow,
    transcript: &AcpTranscript,
    theme: &Theme,
    path_roots: Option<&SessionPathRoots>,
    content_rev: u64,
    tool_meta: &mut Option<CachedToolMeta>,
) -> (Vec<Line<'static>>, bool) {
    match row.kind {
        TranscriptRowKind::Message => {
            let mut out = agent_message_lines(&row.text, theme);
            out.push(Line::default());
            (out, false)
        }
        TranscriptRowKind::UserPrompt => {
            let mut out = if row.attachments.is_empty() {
                user_message_lines(&row.text, theme)
            } else {
                let text = format!("{} [{} attachment(s)]", row.text, row.attachments.len());
                user_message_lines(&text, theme)
            };
            out.push(Line::default());
            (out, false)
        }
        TranscriptRowKind::UserDiffComments => {
            let mut out = user_message_lines(&row.text, theme);
            out.push(Line::default());
            (out, false)
        }
        TranscriptRowKind::ToolStart => {
            let term = row
                .tool_call_id
                .as_deref()
                .and_then(|id| transcript.tool_completion_for(id));
            let mut out =
                render_tool_row_lines(row, term, theme, path_roots, content_rev, tool_meta);
            out.push(Line::default());
            (out, true)
        }
        TranscriptRowKind::ToolComplete
        | TranscriptRowKind::ToolError
        | TranscriptRowKind::ToolStopped => (Vec::new(), false),
        TranscriptRowKind::ElicitationAnswered => {
            let mut out = Vec::new();
            if row.elicitation_answers.is_empty() {
                out.extend(user_message_lines(&row.text, theme));
            } else {
                for answer in &row.elicitation_answers {
                    out.extend(user_message_lines(
                        &format!("{}: {}", answer.question, answer.answer),
                        theme,
                    ));
                }
            }
            out.push(Line::default());
            (out, false)
        }
        TranscriptRowKind::EmptyOutput
        | TranscriptRowKind::ContextReset
        | TranscriptRowKind::SessionCleared
        | TranscriptRowKind::Compacted
        | TranscriptRowKind::Summary
        | TranscriptRowKind::Notice => {
            let kind = match row.kind {
                TranscriptRowKind::Notice => NoteKind::Error,
                TranscriptRowKind::ContextReset | TranscriptRowKind::SessionCleared => {
                    NoteKind::Warning
                }
                _ => NoteKind::Info,
            };
            (vec![note_line(kind, &row.text), Line::default()], false)
        }
    }
}

/// Project the server-owned transcript rows to the TUI's text presentation.
/// Used as the unindexed fallback (e.g. when a unit test mutates
/// `transcript.server_rows` directly) and by transcript-projection unit tests.
fn transcript_lines(
    transcript: &AcpTranscript,
    theme: &Theme,
    path_roots: Option<&SessionPathRoots>,
) -> Vec<Line<'static>> {
    let rows = &transcript.server_rows;
    // Pair each tool call's terminal row (complete / error / stopped) with its
    // `tool_start` so ONE card renders at the start position, the way the old
    // single mutated-in-place row did. Last terminal wins for a reused id.
    let mut completions: HashMap<&str, &TranscriptRow> = HashMap::new();
    for row in rows {
        if is_tool_terminal(row.kind) {
            if let Some(id) = row.tool_call_id.as_deref() {
                completions.insert(id, row);
            }
        }
    }

    let mut out: Vec<Line<'static>> = Vec::new();
    let mut i = 0;
    while i < rows.len() {
        let row = &rows[i];
        match row.kind {
            TranscriptRowKind::Message => {
                // Coalesce consecutive `message` rows sharing a `group_id` into
                // one assistant bubble. When rows were ingested via the indexed
                // reducer this is a single row, so avoid allocating a buffer.
                let group = &row.group_id;
                let start = i;
                while i < rows.len()
                    && rows[i].kind == TranscriptRowKind::Message
                    && &rows[i].group_id == group
                {
                    i += 1;
                }
                if i == start + 1 {
                    out.extend(agent_message_lines(&rows[start].text, theme));
                } else {
                    let mut text = String::new();
                    for r in &rows[start..i] {
                        text.push_str(&r.text);
                    }
                    out.extend(agent_message_lines(&text, theme));
                }
                out.push(Line::default());
                continue;
            }
            TranscriptRowKind::UserPrompt => {
                if row.attachments.is_empty() {
                    out.extend(user_message_lines(&row.text, theme));
                } else {
                    let text = format!("{} [{} attachment(s)]", row.text, row.attachments.len());
                    out.extend(user_message_lines(&text, theme));
                }
                out.push(Line::default());
            }
            TranscriptRowKind::UserDiffComments => {
                out.extend(user_message_lines(&row.text, theme));
                out.push(Line::default());
            }
            TranscriptRowKind::ToolStart => {
                let term = row
                    .tool_call_id
                    .as_deref()
                    .and_then(|id| completions.get(id).copied());
                let mut meta = None;
                out.extend(render_tool_row_lines(
                    row, term, theme, path_roots, 0, &mut meta,
                ));
                out.push(Line::default());
            }
            TranscriptRowKind::ToolComplete
            | TranscriptRowKind::ToolError
            | TranscriptRowKind::ToolStopped => {}
            TranscriptRowKind::ElicitationAnswered => {
                if row.elicitation_answers.is_empty() {
                    out.extend(user_message_lines(&row.text, theme));
                } else {
                    for answer in &row.elicitation_answers {
                        out.extend(user_message_lines(
                            &format!("{}: {}", answer.question, answer.answer),
                            theme,
                        ));
                    }
                }
                out.push(Line::default());
            }
            TranscriptRowKind::EmptyOutput
            | TranscriptRowKind::ContextReset
            | TranscriptRowKind::SessionCleared
            | TranscriptRowKind::Compacted
            | TranscriptRowKind::Summary
            | TranscriptRowKind::Notice => {
                let kind = match row.kind {
                    TranscriptRowKind::Notice => NoteKind::Error,
                    TranscriptRowKind::ContextReset | TranscriptRowKind::SessionCleared => {
                        NoteKind::Warning
                    }
                    _ => NoteKind::Info,
                };
                out.push(note_line(kind, &row.text));
                out.push(Line::default());
            }
        }
        i += 1;
    }
    if out.is_empty() {
        out.push(empty_placeholder_line());
    }
    out
}

fn is_tool_terminal(kind: TranscriptRowKind) -> bool {
    matches!(
        kind,
        TranscriptRowKind::ToolComplete
            | TranscriptRowKind::ToolError
            | TranscriptRowKind::ToolStopped
    )
}

/// A divider / notice row: `· {text}`, dimmed for info and bold for a warning
/// boundary or an error, matching the old inline Note styling.
fn note_line(kind: NoteKind, text: &str) -> Line<'static> {
    let modifier = match kind {
        NoteKind::Info => Modifier::DIM,
        NoteKind::Warning | NoteKind::Error => Modifier::BOLD,
    };
    Line::from(Span::styled(
        format!("· {text}"),
        Style::default().add_modifier(modifier),
    ))
}

fn tool_outcome_from_row(term: &TranscriptRow) -> ToolOutcome {
    match term.kind {
        TranscriptRowKind::ToolComplete => ToolOutcome::Ok,
        TranscriptRowKind::ToolStopped => ToolOutcome::Stopped,
        _ => ToolOutcome::Error,
    }
}

/// Borrow or lazily materialize a terminal tool row's content ONLY when
/// needed (never called for `ToolOutcome::Ok`).
fn completion_content_from_row(term: &TranscriptRow) -> Cow<'_, str> {
    if term.async_subagent {
        Cow::Borrowed("runs in background")
    } else if term.output.is_empty() {
        Cow::Borrowed(term.text.as_str())
    } else {
        Cow::Owned(summarize_output_blocks(&term.output))
    }
}

/// Render a structured completion payload as a single text block for the
/// native TUI, which can't display images/audio inline. Media variants
/// become a `[kind mime]` placeholder; text + text-resources show their
/// text; links/blobs show their uri. See #1818.
fn summarize_output_blocks(blocks: &[ToolOutputBlock]) -> String {
    blocks
        .iter()
        .map(|block| match block {
            ToolOutputBlock::Text { text } => text.clone(),
            ToolOutputBlock::Image { mime_type, .. } => format!("[image {mime_type}]"),
            ToolOutputBlock::Audio { mime_type, .. } => format!("[audio {mime_type}]"),
            ToolOutputBlock::ResourceLink { name, uri, .. } => format!("[link {name}: {uri}]"),
            ToolOutputBlock::Resource {
                uri,
                text: Some(text),
                ..
            } => format!("{text}\n[resource {uri}]"),
            ToolOutputBlock::Resource {
                uri, text: None, ..
            } => format!("[resource {uri}]"),
        })
        .collect::<Vec<_>>()
        .join("\n")
}

/// Return the first `max_chars` characters of `s`, or `None` if `s`
/// is already short enough. Char-safe so an LLM response that places a
/// multi-byte codepoint at the truncation boundary doesn't panic the
/// TUI (byte-slicing `&s[..N]` would).
fn truncate_chars(s: &str, max_chars: usize) -> Option<&str> {
    let mut iter = s.char_indices();
    iter.nth(max_chars).map(|(byte_idx, _)| &s[..byte_idx])
}

/// Arg-name variants the agents use for a tool's primary path, command,
/// and edit before/after text. Mirrors the web structured view's `pickStr` key
/// lists in `web/src/components/acp/ToolCards.tsx` so the TUI and the
/// dashboard surface the same field across agent versions.
const PATH_KEYS: &[&str] = &["path", "file_path", "filePath", "filename"];
const OLD_KEYS: &[&str] = &["old_string", "oldString", "old_str"];
const NEW_KEYS: &[&str] = &["new_string", "newString", "new_str", "content"];
const CMD_KEYS: &[&str] = &["command", "cmd", "args"];

/// +/- lines beyond this budget collapse into a "+N more" footer so a
/// large Edit can't flood the transcript on a narrow terminal.
const TOOL_DIFF_MAX_LINES: usize = 20;
/// Read/execute output previews are capped to this many lines.
const TOOL_PREVIEW_MAX_LINES: usize = 12;

/// Borrowed render of a `tool_start` row paired with its optional terminal row.
/// Never clones `tool.diffs` / `tool.args_preview` / `term.text` when
/// `ToolOutcome::Ok`, and caches parsed target + `(+added, -removed)` diff
/// counts once per `content_rev`.
fn render_tool_row_lines(
    start: &TranscriptRow,
    term: Option<&TranscriptRow>,
    theme: &Theme,
    path_roots: Option<&SessionPathRoots>,
    content_rev: u64,
    tool_meta: &mut Option<CachedToolMeta>,
) -> Vec<Line<'static>> {
    let tool = start.tool.as_ref();
    let name = tool.map(|t| t.name.as_str()).unwrap_or(start.text.as_str());
    let kind = tool.map(|t| t.kind.as_str()).unwrap_or("");
    let args_str = tool.map(|t| t.args_preview.as_str()).unwrap_or("");
    let diffs = tool.map(|t| t.diffs.as_slice()).unwrap_or(&[]);

    if let Some(term_row) = term {
        if tool_outcome_from_row(term_row) == ToolOutcome::Ok {
            // Skip `term_row.text` and `term_row.output` completely for
            // successful tools, and reuse cached target + diff counts.
            return vec![compact_tool_line_borrowed(
                name,
                kind,
                args_str,
                diffs,
                theme,
                path_roots,
                content_rev,
                tool_meta,
            )];
        }
    }

    let completion = term.map(|t| (tool_outcome_from_row(t), completion_content_from_row(t)));
    render_tool_detail_borrowed(
        name,
        kind,
        args_str,
        diffs,
        completion.as_ref().map(|(o, c)| (*o, c.as_ref())),
        theme,
        path_roots,
    )
}

/// Render one tool call from the presentation view-model (used by unit tests).
#[cfg(test)]
fn render_tool_lines(
    tool: &ToolCallRow,
    theme: &Theme,
    path_roots: Option<&SessionPathRoots>,
) -> Vec<Line<'static>> {
    if tool
        .completed
        .as_ref()
        .is_some_and(|completion| completion.outcome == ToolOutcome::Ok)
    {
        let mut meta = None;
        return vec![compact_tool_line_borrowed(
            &tool.name,
            &tool.kind,
            &tool.args,
            &tool.diffs,
            theme,
            path_roots,
            0,
            &mut meta,
        )];
    }
    render_tool_detail_borrowed(
        &tool.name,
        &tool.kind,
        &tool.args,
        &tool.diffs,
        tool.completed
            .as_ref()
            .map(|c| (c.outcome, c.content.as_str())),
        theme,
        path_roots,
    )
}

fn compute_tool_meta(
    kind: &str,
    args_str: &str,
    diffs: &[crate::acp::state::DiffPreview],
    content_rev: u64,
) -> CachedToolMeta {
    let args = if diffs.is_empty() {
        parse_args_object(args_str)
    } else {
        None
    };
    let (raw_target, target_is_path) = if let Some(diff) = diffs.first() {
        (Some(diff.path.clone()), true)
    } else {
        match kind {
            "edit" | "write" | "read" | "delete" | "move" => (
                pick_str(args.as_ref(), PATH_KEYS).map(ToString::to_string),
                true,
            ),
            "execute" => (
                pick_str(args.as_ref(), CMD_KEYS)
                    .and_then(|command| command.lines().next())
                    .map(ToString::to_string),
                false,
            ),
            _ => (None, false),
        }
    };
    let diff_counts = tool_diff_counts_borrowed(diffs, args.as_ref());
    CachedToolMeta {
        content_rev,
        raw_target,
        target_is_path,
        diff_counts,
    }
}

#[allow(clippy::too_many_arguments)]
fn compact_tool_line_borrowed(
    name: &str,
    kind: &str,
    args_str: &str,
    diffs: &[crate::acp::state::DiffPreview],
    theme: &Theme,
    path_roots: Option<&SessionPathRoots>,
    content_rev: u64,
    tool_meta: &mut Option<CachedToolMeta>,
) -> Line<'static> {
    let reuse = tool_meta
        .as_ref()
        .is_some_and(|m| content_rev != 0 && m.content_rev == content_rev);
    if !reuse {
        *tool_meta = Some(compute_tool_meta(kind, args_str, diffs, content_rev));
    }
    let meta = tool_meta.as_ref().expect("populated above");
    let target = meta.raw_target.as_deref().map(|raw| {
        if meta.target_is_path {
            relative_display_path(raw, path_roots)
        } else {
            raw.to_string()
        }
    });
    let mut spans = vec![
        Span::styled("✓ ", Style::default().fg(theme.running)),
        Span::styled(
            name.to_string(),
            Style::default().add_modifier(Modifier::BOLD),
        ),
    ];
    if let Some(target) = target.filter(|target| !target.is_empty()) {
        spans.push(Span::styled(
            format!(" · {target}"),
            Style::default().fg(theme.hint),
        ));
    }
    let (added, removed) = meta.diff_counts;
    if added > 0 || removed > 0 {
        spans.push(Span::styled(
            format!(" · +{added} -{removed}"),
            Style::default().fg(theme.hint),
        ));
    }
    Line::from(spans)
}

fn render_tool_detail_borrowed(
    name: &str,
    kind: &str,
    args_str: &str,
    diffs: &[crate::acp::state::DiffPreview],
    completion: Option<(ToolOutcome, &str)>,
    theme: &Theme,
    path_roots: Option<&SessionPathRoots>,
) -> Vec<Line<'static>> {
    let mut lines = Vec::new();
    let header = format!(
        "tool {} · {}",
        match completion {
            None => "▶",
            Some((ToolOutcome::Ok, _)) => "✓",
            Some((ToolOutcome::Stopped, _)) => "◼",
            Some((ToolOutcome::Error, _)) => "✗",
        },
        name
    );
    lines.push(Line::from(Span::styled(
        header,
        Style::default().add_modifier(Modifier::BOLD),
    )));

    // Structured per-file diffs win over the args-derived compact diff:
    // they cover multi-file patches (Codex apply_patch) and tools whose
    // args carry no old/new text. Any tool kind can ship them.
    if !diffs.is_empty() {
        lines.extend(render_structured_diffs(diffs, theme, path_roots));
        return lines;
    }

    let args = parse_args_object(args_str);
    let body = match kind {
        "edit" | "write" => render_edit_body(args.as_ref(), theme, path_roots),
        "execute" => render_execute_body(args.as_ref(), completion),
        "read" => render_read_body(args.as_ref(), completion, path_roots),
        "delete" => render_delete_body(args.as_ref(), path_roots),
        _ => None,
    };
    lines.extend(body.unwrap_or_else(|| render_generic_body(args_str, completion)));
    lines
}

fn tool_diff_counts_borrowed(
    diffs: &[crate::acp::state::DiffPreview],
    args: Option<&serde_json::Map<String, serde_json::Value>>,
) -> (usize, usize) {
    let mut added = 0;
    let mut removed = 0;
    let mut count = |old: &str, new: &str| {
        for change in TextDiff::from_lines(old, new).iter_all_changes() {
            match change.tag() {
                ChangeTag::Insert => added += 1,
                ChangeTag::Delete => removed += 1,
                ChangeTag::Equal => {}
            }
        }
    };
    if diffs.is_empty() {
        if let Some(new) = pick_str(args, NEW_KEYS) {
            count(pick_str(args, OLD_KEYS).unwrap_or(""), new);
        }
    } else {
        for diff in diffs {
            count(
                diff.old_text.as_deref().unwrap_or(""),
                diff.new_text.as_deref().unwrap_or(""),
            );
        }
    }
    (added, removed)
}

/// Per-file compact diffs from the structured `tool_call.diffs` payload:
/// each file's (shortened) path followed by its +/- lines, sharing the
/// same budget as the args-derived diff so a large patch stays bounded.
fn render_structured_diffs(
    diffs: &[crate::acp::state::DiffPreview],
    theme: &Theme,
    path_roots: Option<&SessionPathRoots>,
) -> Vec<Line<'static>> {
    let mut out = Vec::new();
    for diff in diffs {
        let path = relative_display_path(&diff.path, path_roots);
        out.push(Line::from(format!("  {path}")));
        out.extend(diff_lines(
            diff.old_text.as_deref().unwrap_or(""),
            diff.new_text.as_deref().unwrap_or(""),
            theme,
        ));
    }
    out
}

/// Parse `args_preview` as a JSON object. Mirrors the web structured view's
/// `parseJsonObject`: returns `None` for non-object, unparsable, or
/// truncated payloads so callers fall back to the generic renderer.
fn parse_args_object(args: &str) -> Option<serde_json::Map<String, serde_json::Value>> {
    match serde_json::from_str::<serde_json::Value>(args) {
        Ok(serde_json::Value::Object(map)) => Some(map),
        _ => None,
    }
}

/// First string-valued key from `keys`, mirroring the web `pickStr`.
fn pick_str<'a>(
    args: Option<&'a serde_json::Map<String, serde_json::Value>>,
    keys: &[&str],
) -> Option<&'a str> {
    let args = args?;
    keys.iter().find_map(|k| match args.get(*k) {
        Some(serde_json::Value::String(s)) => Some(s.as_str()),
        _ => None,
    })
}

/// Edit/Write: the file path plus a compact line diff built from the
/// `old_string`/`new_string` (or `content`) args, the same source the
/// web Edit card uses. `None` when no after-text arg is present (the
/// generic renderer then handles it).
fn render_edit_body(
    args: Option<&serde_json::Map<String, serde_json::Value>>,
    theme: &Theme,
    path_roots: Option<&SessionPathRoots>,
) -> Option<Vec<Line<'static>>> {
    let new = pick_str(args, NEW_KEYS)?;
    let old = pick_str(args, OLD_KEYS).unwrap_or("");
    if old.is_empty() && new.is_empty() {
        return None;
    }
    let path = relative_display_path(
        pick_str(args, PATH_KEYS).unwrap_or("(unknown file)"),
        path_roots,
    );
    let mut lines = vec![Line::from(format!("  {path}"))];
    lines.extend(diff_lines(old, new, theme));
    Some(lines)
}

/// Compact line diff in the style of `src/tui/diff/render.rs`: only the
/// changed (`+`/`-`) lines, bounded to `TOOL_DIFF_MAX_LINES`.
fn diff_lines(old: &str, new: &str, theme: &Theme) -> Vec<Line<'static>> {
    let diff = TextDiff::from_lines(old, new);
    let mut out = Vec::new();
    let mut hidden = 0usize;
    for change in diff.iter_all_changes() {
        let (sign, style) = match change.tag() {
            ChangeTag::Delete => ("-", Style::default().fg(theme.diff_delete)),
            ChangeTag::Insert => ("+", Style::default().fg(theme.diff_add)),
            // Context lines carry no signal in the compact card; drop them.
            ChangeTag::Equal => continue,
        };
        if out.len() >= TOOL_DIFF_MAX_LINES {
            hidden += 1;
            continue;
        }
        let text = change.value();
        let text = text.strip_suffix('\n').unwrap_or(text);
        out.push(Line::from(Span::styled(format!("  {sign} {text}"), style)));
    }
    if hidden > 0 {
        out.push(Line::from(Span::styled(
            format!("  … +{hidden} more diff lines; press `o` for full"),
            Style::default().fg(theme.dimmed),
        )));
    }
    if out.is_empty() {
        out.push(Line::from(Span::styled(
            "  (no textual changes)",
            Style::default().fg(theme.dimmed),
        )));
    }
    out
}

/// Execute: the command plus a bounded preview of its output.
fn render_execute_body(
    args: Option<&serde_json::Map<String, serde_json::Value>>,
    completion: Option<(ToolOutcome, &str)>,
) -> Option<Vec<Line<'static>>> {
    let command = pick_str(args, CMD_KEYS)?;
    let cmd_lines: Vec<&str> = command.lines().collect();
    let mut lines = vec![Line::from(format!(
        "  $ {}",
        cmd_lines.first().copied().unwrap_or("")
    ))];
    if cmd_lines.len() > 1 {
        lines.push(Line::from(Span::styled(
            format!("    (+{} more command lines)", cmd_lines.len() - 1),
            Style::default().add_modifier(Modifier::DIM),
        )));
    }
    lines.extend(output_preview_lines(completion));
    Some(lines)
}

/// Read: the file path plus a bounded preview of the read content.
fn render_read_body(
    args: Option<&serde_json::Map<String, serde_json::Value>>,
    completion: Option<(ToolOutcome, &str)>,
    path_roots: Option<&SessionPathRoots>,
) -> Option<Vec<Line<'static>>> {
    let path = relative_display_path(pick_str(args, PATH_KEYS)?, path_roots);
    let mut lines = vec![Line::from(format!("  {path}"))];
    lines.extend(output_preview_lines(completion));
    Some(lines)
}

/// Delete: just the target path.
fn render_delete_body(
    args: Option<&serde_json::Map<String, serde_json::Value>>,
    path_roots: Option<&SessionPathRoots>,
) -> Option<Vec<Line<'static>>> {
    let path = relative_display_path(pick_str(args, PATH_KEYS)?, path_roots);
    Some(vec![Line::from(format!("  {path}"))])
}

/// What to show when a finished tool shipped no content body. A stopped call
/// is the turn-end sweep closing an open call, not a failure, so it must not
/// read as one.
fn empty_output_note(outcome: ToolOutcome) -> &'static str {
    match outcome {
        ToolOutcome::Ok => "  (no output)",
        ToolOutcome::Stopped => "  (stopped when the turn ended)",
        ToolOutcome::Error => "  (tool failed; press `o` for details)",
    }
}

/// Slice `content` to its first `max_lines` lines (matching `str::lines()`
/// semantics) and count total lines without allocating or running ANSI parsing
/// on lines beyond the cap.
fn preview_head_and_total(content: &str, max_lines: usize) -> (&str, usize) {
    let bytes = content.as_bytes();
    let mut total = 0usize;
    let mut head_end = bytes.len();
    let mut start = 0usize;
    while start < bytes.len() {
        total += 1;
        let next_nl = bytes[start..].iter().position(|&b| b == b'\n');
        let line_end = match next_nl {
            Some(rel) => start + rel,
            None => bytes.len(),
        };
        if total == max_lines {
            head_end = if line_end > start && bytes[line_end - 1] == b'\r' {
                line_end - 1
            } else {
                line_end
            };
        }
        match next_nl {
            Some(rel) => start = start + rel + 1,
            None => break,
        }
    }
    (&content[..head_end], total)
}

fn output_preview_lines(completion: Option<(ToolOutcome, &str)>) -> Vec<Line<'static>> {
    let Some((outcome, content)) = completion else {
        return vec![Line::from(Span::styled(
            "  (running…)",
            Style::default().add_modifier(Modifier::DIM),
        ))];
    };
    if content.is_empty() {
        return vec![Line::from(empty_output_note(outcome).to_string())];
    }
    // Slice to the first TOOL_PREVIEW_MAX_LINES lines BEFORE calling
    // ansi_to_tui::IntoText::into_text() so large failing command outputs do
    // not parse thousands of discarded lines.
    let (head, total) = preview_head_and_total(content, TOOL_PREVIEW_MAX_LINES);
    let styled = styled_output_lines(head);
    let mut out = Vec::with_capacity(styled.len().min(TOOL_PREVIEW_MAX_LINES) + 1);
    for mut line in styled.into_iter().take(TOOL_PREVIEW_MAX_LINES) {
        line.spans.insert(0, Span::raw("  "));
        out.push(line);
    }
    if total > TOOL_PREVIEW_MAX_LINES {
        out.push(Line::from(Span::styled(
            format!(
                "  … +{} more lines; press `o` for full",
                total - TOOL_PREVIEW_MAX_LINES
            ),
            Style::default().add_modifier(Modifier::DIM),
        )));
    }
    out
}

/// Tool output as display lines, interpreting ANSI SGR color/style
/// sequences the way the web execute card does (a `cargo test` or
/// `eslint` run keeps its colors instead of leaking `\x1b[31m`
/// escapes). Plain text takes the cheap path untouched; a parse
/// failure falls back to the raw text rather than dropping output.
fn styled_output_lines(content: &str) -> Vec<Line<'static>> {
    if content.contains('\u{1b}') {
        if let Ok(text) = content.into_text() {
            return text.lines;
        }
    }
    content.lines().map(|l| Line::from(l.to_string())).collect()
}

/// Generic one-liner fallback for unknown tool kinds: the truncated args
/// preview plus a truncated output snapshot. This is the pre-#1702
/// rendering, preserved verbatim so unrecognized tools are unchanged.
fn render_generic_body(
    args_str: &str,
    completion: Option<(ToolOutcome, &str)>,
) -> Vec<Line<'static>> {
    let mut lines = Vec::new();
    if !args_str.is_empty() {
        let truncated = match truncate_chars(args_str, 200) {
            Some(head) => format!("  $ {head}…"),
            None => format!("  $ {args_str}"),
        };
        lines.push(Line::from(truncated));
    }
    if let Some((outcome, content)) = completion {
        if content.is_empty() {
            lines.push(Line::from(empty_output_note(outcome).to_string()));
        } else {
            let (body, truncated) = match truncate_chars(content, 400) {
                Some(head) => (head, true),
                None => (content, false),
            };
            for mut line in styled_output_lines(body) {
                line.spans.insert(0, Span::raw("  "));
                lines.push(line);
            }
            if truncated {
                lines.push(Line::from(
                    "  … (output truncated; press `o` for full)".to_string(),
                ));
            }
        }
    }
    lines
}

fn help_hint(focus: Focus) -> &'static str {
    match focus {
        // The composer is the resting state, so keep its hint to the two
        // things that aren't obvious from the placeholder: how to send
        // and how to leave. Scrolling is just the wheel / PageUp-Down;
        // Ctrl+Q leaves the view (Esc interrupts the agent, like native).
        Focus::Composer => " Enter to send · Ctrl+Q to exit ",
        // Kept to 31 chars, under the 33 this arm had before the pane key was
        // added: `render_status` only paints the hint when the status row has
        // `len + 24` columns to spare, so a longer string silently drops the
        // whole hint (`Ctrl+Q`, the way out, included) on a narrow terminal.
        Focus::Transcript => " scroll · p pane · Ctrl+Q exit ",
        Focus::Approval => " a allow · A always · d deny · Esc stop ",
        Focus::Pane => " scroll to read · Esc to close ",
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::acp::client::discovery::Source;
    use crate::acp::client::{DaemonEndpoint, HttpClient};

    fn test_state() -> StructuredViewState {
        let endpoint = DaemonEndpoint::new("http://127.0.0.1:8080".into(), None, Source::Env);
        let http = HttpClient::new(endpoint.clone()).unwrap();
        StructuredViewState::new("s-1".into(), endpoint, http, None)
    }

    #[test]
    fn queued_strip_height_is_zero_when_empty() {
        let state = test_state();
        assert_eq!(queued_strip_height(&state), 0);
    }

    #[test]
    fn queued_strip_stays_one_row_with_any_number_of_entries() {
        let mut state = test_state();
        state.queue.push("one".into());
        assert_eq!(queued_strip_height(&state), 1);
        state.queue.push("two".into());
        state.queue.push("three".into());
        assert_eq!(queued_strip_height(&state), 1);
        state.queue.push("four".into());
        state.queue.push("five".into());
        assert_eq!(queued_strip_height(&state), 1);
    }

    #[test]
    fn composer_height_reserves_one_prompt_separator() {
        let mut state = test_state();
        assert_eq!(composer_height(&state), 2);
        state.composer.insert_newline();
        state.composer.insert_newline();
        assert_eq!(composer_height(&state), 4);
        for _ in 0..10 {
            state.composer.insert_newline();
        }
        assert_eq!(
            composer_height(&state),
            COMPOSER_MAX_CONTENT_ROWS + COMPOSER_CHROME_ROWS
        );
    }

    #[test]
    fn approval_actions_read_as_key_hints_not_buttons() {
        let line = approval_actions_line(&Theme::default(), true);
        let text: String = line
            .spans
            .iter()
            .map(|span| span.content.as_ref())
            .collect();
        assert!(text.contains("a allow once"), "{text:?}");
        assert!(text.contains("A always"), "{text:?}");
        assert!(text.contains("d deny"), "{text:?}");
        assert!(!text.contains('['), "button chrome leaked: {text:?}");
        assert!(!text.contains(']'), "button chrome leaked: {text:?}");
    }

    /// Wrap one line and return the resulting row count.
    fn wrap_rows(line: Line<'static>, width: u16) -> usize {
        let mut out = Vec::new();
        wrap_line_into(line, width, &mut out);
        out.len()
    }

    #[test]
    fn wrap_hard_breaks_unbreakable_text() {
        // 40 chars, no spaces, at width 10: four hard-broken rows.
        assert_eq!(wrap_rows(Line::from("a".repeat(40)), 10), 4);
    }

    #[test]
    fn wrap_keeps_empty_line_as_one_row() {
        assert_eq!(wrap_rows(Line::default(), 10), 1);
    }

    #[test]
    fn wrap_survives_zero_width() {
        // Degenerate area (e.g. during teardown): the width floors to 1
        // instead of dividing by zero.
        assert_eq!(wrap_rows(Line::from("x"), 0), 1);
    }

    #[test]
    fn wrap_streaming_growth_adds_rows() {
        // Regression for the agent-message auto-scroll bug: as a single
        // logical line grows, the wrapped row count must grow so
        // `scroll_offset = u16::MAX` keeps tracking the bottom.
        assert!(
            wrap_rows(Line::from("a".repeat(200)), 40) > wrap_rows(Line::from("a".repeat(20)), 40)
        );
    }

    #[test]
    fn wrap_breaks_at_word_boundary_and_keeps_styles() {
        let styled = Style::default().add_modifier(Modifier::BOLD);
        let line = Line::from(vec![
            Span::raw("hello brave "),
            Span::styled("new world", styled),
        ]);
        let mut out = Vec::new();
        wrap_line_into(line, 12, &mut out);
        let texts: Vec<String> = out
            .iter()
            .map(|l| l.spans.iter().map(|s| s.content.as_ref()).collect())
            .collect();
        // Breaks at the space before "new", dropping the break space.
        assert_eq!(
            texts,
            vec!["hello brave".to_string(), "new world".to_string()]
        );
        // The bold style survives on the wrapped-away words.
        assert!(out[1]
            .spans
            .iter()
            .any(|s| s.style == styled && s.content.contains("new")));
    }

    #[test]
    fn truncate_chars_returns_none_when_already_short() {
        assert_eq!(truncate_chars("hi", 10), None);
    }

    #[test]
    fn truncate_chars_respects_utf8_codepoint_boundaries() {
        // Regression for the byte-slice panic: a 4-byte codepoint
        // straddling the requested byte boundary used to crash the
        // TUI with `byte index N is not a char boundary`.
        // 3 ASCII + 4-byte emoji (U+1F600) repeated; ask for 4 chars.
        let s = "abc😀def😀ghi😀";
        let head = truncate_chars(s, 4).expect("longer than 4 chars");
        assert_eq!(head, "abc😀");
        assert!(s.chars().count() > 4);
    }

    #[test]
    fn truncate_chars_handles_pure_multibyte_input() {
        // Pure non-ASCII (CJK ideographs are 3 bytes each in UTF-8).
        let s = "日本語のテスト";
        let head = truncate_chars(s, 3).expect("longer than 3 chars");
        assert_eq!(head, "日本語");
    }

    /// Concatenated text of every span on a line, gutter included.
    fn line_text(line: &Line) -> String {
        line.spans.iter().map(|s| s.content.as_ref()).collect()
    }

    /// True if any span on the line carries the given modifier.
    fn line_has_modifier(line: &Line, modifier: Modifier) -> bool {
        line.spans
            .iter()
            .any(|s| s.style.add_modifier.contains(modifier))
    }

    /// No span on any rendered line should keep a foreground color, so
    /// markdown output tracks the app theme instead of tui-markdown's
    /// built-in palette.
    fn no_span_has_fg(lines: &[Line]) -> bool {
        lines
            .iter()
            .all(|l| l.spans.iter().all(|s| s.style.fg.is_none()))
    }

    #[test]
    fn agent_message_styles_markdown_and_drops_raw_markers() {
        let lines = render_agent_message_lines("# Title\n\n**bold** and `code`");
        let joined: String = lines.iter().map(line_text).collect::<Vec<_>>().join("\n");
        // Raw markdown punctuation is consumed by the parser.
        assert!(!joined.contains('#'), "heading marker leaked: {joined:?}");
        assert!(!joined.contains("**"), "bold marker leaked: {joined:?}");
        assert!(!joined.contains('`'), "code-span marker leaked: {joined:?}");
        // Visible text survives.
        assert!(joined.contains("Title"));
        assert!(joined.contains("bold"));
        assert!(joined.contains("code"));
        // At least one line carries BOLD styling (heading and/or strong).
        assert!(
            lines.iter().any(|l| line_has_modifier(l, Modifier::BOLD)),
            "expected BOLD styling somewhere: {lines:?}"
        );
        // Colors are stripped so the theme owns the palette.
        assert!(no_span_has_fg(&lines), "fg color leaked: {lines:?}");
    }

    #[test]
    fn agent_message_renders_fenced_code_without_fence_lines() {
        let lines = render_agent_message_lines("before\n\n```\nlet x = 1;\n```\n\nafter");
        let texts: Vec<String> = lines.iter().map(line_text).collect();
        // The ``` fence markers must not appear as literal text.
        assert!(
            texts.iter().all(|t| !t.contains("```")),
            "fence markers leaked: {texts:?}"
        );
        // Code content and surrounding prose are present.
        let joined = texts.join("\n");
        assert!(joined.contains("let x = 1;"));
        assert!(joined.contains("before"));
        assert!(joined.contains("after"));
    }

    #[test]
    fn agent_message_honors_single_newlines() {
        // A reply formatted one-item-per-line must keep its line breaks
        // (markdown soft breaks), matching how a native agent prints it,
        // instead of collapsing into one wrapped paragraph.
        let lines = render_agent_message_lines("1\n2\n3");
        let texts: Vec<String> = lines.iter().map(line_text).collect();
        assert!(
            texts.iter().any(|t| t.trim() == "1") && texts.iter().any(|t| t.trim() == "3"),
            "each source line should render as its own row: {texts:?}"
        );
    }

    #[test]
    fn agent_message_has_no_speaker_label() {
        // The agent's reply is plain body text: no "aoe" gutter, no
        // speaker label. The user's turns are what stand out, not this.
        let lines = render_agent_message_lines("line one\n\nline two");
        for line in &lines {
            let text = line_text(line);
            assert!(
                !text.trim_start().starts_with("aoe"),
                "agent message must carry no speaker label: {text:?}"
            );
        }
        assert!(line_text(&lines[0]).contains("line one"));
    }

    #[test]
    fn user_message_uses_one_chevron_and_no_background() {
        use crate::tui::styles::load_theme;
        let theme = load_theme("empire");
        let lines = user_message_lines("first\nsecond", &theme);
        assert_eq!(lines.len(), 2);
        assert_eq!(line_text(&lines[0]), "› first");
        assert_eq!(line_text(&lines[1]), "  second");
        assert!(!line_text(&lines[0]).contains("you"));
        assert!(
            lines
                .iter()
                .flat_map(|line| &line.spans)
                .all(|span| span.style.bg.is_none()),
            "user turns must stay open, not render as filled cards: {lines:?}"
        );
    }

    use crate::acp::state::AvailableCommand;
    use ratatui::backend::TestBackend;
    use ratatui::Terminal;

    fn cmd(name: &str, desc: &str) -> AvailableCommand {
        AvailableCommand {
            name: name.to_string(),
            description: desc.to_string(),
            accepts_input: false,
        }
    }

    #[test]
    fn agent_message_renders_list_markers_without_dashes() {
        let lines = render_agent_message_lines("- one\n- two\n\n1. first\n2. second");
        let texts: Vec<String> = lines.iter().map(line_text).collect();
        let joined = texts.join("\n");
        // Bullet items get `•`, not the raw `-` marker.
        assert!(joined.contains("• one"), "{texts:?}");
        assert!(joined.contains("• two"), "{texts:?}");
        // Ordered items keep their numbers.
        assert!(joined.contains("1. first"), "{texts:?}");
        assert!(joined.contains("2. second"), "{texts:?}");
        // No line is just the raw `- ` source marker.
        assert!(
            texts.iter().all(|t| !t.trim_start().starts_with("- ")),
            "{texts:?}"
        );
    }

    #[test]
    fn agent_message_empty_falls_back_to_placeholder() {
        for input in ["", "   ", "\n\n"] {
            let lines = render_agent_message_lines(input);
            assert_eq!(lines.len(), 1, "input {input:?}");
            assert_eq!(line_text(&lines[0]), "…");
        }
    }

    #[test]
    fn picker_lines_window_follows_selection_past_cap() {
        let cmds: Vec<AvailableCommand> = (0..10).map(|i| cmd(&format!("c{i}"), "")).collect();
        let refs: Vec<&AvailableCommand> = cmds.iter().collect();
        // Selecting row 9 with a 3-row cap must keep it inside the window.
        let lines = picker_lines(&refs, 9, 3);
        assert_eq!(lines.len(), 3);
        // Window should be rows 7,8,9; row 9 is the last visible line.
        let last = &lines[2];
        let text: String = last.spans.iter().map(|s| s.content.as_ref()).collect();
        assert!(text.contains("/c9"), "expected /c9 in {text:?}");
        assert!(text.starts_with("▶"), "selected row marked: {text:?}");
    }

    #[test]
    fn pane_overlay_paints_its_own_close_hint() {
        let endpoint = DaemonEndpoint::new(
            "http://127.0.0.1:8080".to_string(),
            None,
            Source::LocalDaemon,
        );
        let http = HttpClient::new(endpoint.clone()).expect("http client");
        let mut state = StructuredViewState::new("sess".to_string(), endpoint, http, None);
        state.focus = Focus::Pane;
        state.plugin_ui = serde_json::from_value(serde_json::json!({
            "entries": [{
                "plugin_id": "gh", "slot": "pane", "id": "p", "session_id": "sess",
                "payload": {"title": "GitHub", "blocks": [{"kind": "heading", "text": "Checks"}]}
            }],
            "notifications": [],
        }))
        .expect("snapshot");

        let theme = crate::tui::styles::load_theme_with_mode("empire", false);
        let mut terminal = Terminal::new(TestBackend::new(80, 24)).expect("terminal");
        terminal
            .draw(|f| {
                render(f, f.area(), &theme, &state, true);
            })
            .expect("draw");
        let dump: String = terminal
            .backend()
            .buffer()
            .content()
            .iter()
            .map(|c| c.symbol())
            .collect();

        assert!(dump.contains("GitHub"), "pane content missing");
        // The status-line hint for this focus sits under the overlay in every
        // geometry, so the overlay has to carry the way out itself.
        assert!(
            dump.contains("Esc to close"),
            "close hint missing: {dump:?}"
        );
    }

    #[test]
    fn render_shows_slash_picker_overlay() {
        let endpoint = DaemonEndpoint::new(
            "http://127.0.0.1:8080".to_string(),
            None,
            Source::LocalDaemon,
        );
        let http = HttpClient::new(endpoint.clone()).expect("http client");
        let mut state = StructuredViewState::new("sess".to_string(), endpoint, http, None);
        state.focus = Focus::Composer;
        state.transcript.available_commands =
            vec![cmd("compact", "shrink context"), cmd("clear", "wipe")];
        state.composer.insert_str("/comp");
        assert!(state.slash_picker_open());

        let theme = crate::tui::styles::load_theme_with_mode("empire", false);
        let backend = TestBackend::new(80, 24);
        let mut terminal = Terminal::new(backend).expect("terminal");
        terminal
            .draw(|f| {
                render(f, f.area(), &theme, &state, true);
            })
            .expect("draw");

        let buf = terminal.backend().buffer().clone();
        let dump: String = buf.content().iter().map(|c| c.symbol()).collect();
        assert!(dump.contains("Commands"), "picker title missing");
        assert!(dump.contains("/compact"), "command label missing");
        assert!(dump.contains('▶'), "selection marker missing");
    }

    #[test]
    fn short_terminal_keeps_selected_row_visible() {
        // Regression: on a short terminal the popup's drawable height is
        // tiny, but the window was sized to SLASH_PICKER_MAX_ROWS, so a
        // bottom selection painted above the fold and vanished. Render a
        // 9-row terminal with many commands, select the last, and assert
        // the selected label + marker actually paint.
        let endpoint = DaemonEndpoint::new(
            "http://127.0.0.1:8080".to_string(),
            None,
            Source::LocalDaemon,
        );
        let http = HttpClient::new(endpoint.clone()).expect("http client");
        let mut state = StructuredViewState::new("sess".to_string(), endpoint, http, None);
        state.focus = Focus::Composer;
        state.transcript.available_commands =
            (0..12).map(|i| cmd(&format!("cmd{i:02}"), "")).collect();
        state.composer.insert_str("/cmd");
        assert!(state.slash_picker_open());
        // Drive the highlight to the last match.
        let last = state.slash_matches().len() - 1;
        state.move_slash_selection(last as i32);
        let last_name = state.slash_matches()[last].name.clone();

        let theme = crate::tui::styles::load_theme_with_mode("empire", false);
        let backend = TestBackend::new(40, 9);
        let mut terminal = Terminal::new(backend).expect("terminal");
        terminal
            .draw(|f| {
                render(f, f.area(), &theme, &state, true);
            })
            .expect("draw");

        let buf = terminal.backend().buffer().clone();
        let dump: String = buf.content().iter().map(|c| c.symbol()).collect();
        assert!(
            dump.contains('▶'),
            "selection marker missing on short terminal"
        );
        assert!(
            dump.contains(&format!("/{last_name}")),
            "selected row /{last_name} scrolled off-screen: {dump:?}"
        );
    }

    fn tool_row(kind: &str, args: &str, completion: Option<(bool, &str)>) -> ToolCallRow {
        use super::super::reducer::ToolCompletion;
        ToolCallRow {
            name: "Tool".into(),
            kind: kind.into(),
            args: args.into(),
            diffs: Vec::new(),
            completed: completion.map(|(ok, content)| ToolCompletion {
                outcome: if ok {
                    ToolOutcome::Ok
                } else {
                    ToolOutcome::Error
                },
                content: content.into(),
            }),
        }
    }

    #[test]
    fn structured_diffs_win_over_args_derived_diff() {
        use crate::acp::state::DiffPreview;
        let mut row = tool_row(
            "edit",
            r#"{"file_path":"args.rs","old_string":"stale","new_string":"ignored"}"#,
            None,
        );
        row.diffs = vec![
            DiffPreview {
                path: "src/one.rs".into(),
                old_text: Some("let a = 1;".into()),
                new_text: Some("let a = 2;".into()),
                created_at: chrono::Utc::now(),
            },
            DiffPreview {
                path: "src/two.rs".into(),
                old_text: None,
                new_text: Some("brand new".into()),
                created_at: chrono::Utc::now(),
            },
        ];
        let out = joined(&render_tool_lines(&row, &Theme::default(), None));
        // Both files render with their own diff bodies.
        assert!(out.contains("src/one.rs"), "{out:?}");
        assert!(out.contains("- let a = 1;"), "{out:?}");
        assert!(out.contains("+ let a = 2;"), "{out:?}");
        assert!(out.contains("src/two.rs"), "{out:?}");
        assert!(out.contains("+ brand new"), "{out:?}");
        // The args-derived diff is superseded, not rendered too.
        assert!(!out.contains("stale"), "{out:?}");
    }

    #[test]
    fn markdown_links_show_text_and_dimmed_url() {
        let lines = render_agent_message_lines("see [the docs](https://example.com/d) here");
        let joined: String = lines.iter().map(line_text).collect::<Vec<_>>().join("\n");
        assert!(joined.contains("the docs"), "{joined:?}");
        assert!(joined.contains("(https://example.com/d)"), "{joined:?}");
        // Raw markdown link punctuation is consumed.
        assert!(!joined.contains("["), "{joined:?}");
    }

    #[test]
    fn markdown_autolink_url_not_repeated() {
        let lines = render_agent_message_lines("see <https://example.com> here");
        let joined: String = lines.iter().map(line_text).collect::<Vec<_>>().join("\n");
        assert_eq!(
            joined.matches("https://example.com").count(),
            1,
            "autolink URL must not repeat: {joined:?}"
        );
    }

    #[test]
    fn markdown_tables_render_rows_without_raw_pipes_leaking() {
        let lines = render_agent_message_lines(
            "| Name | Value |\n| --- | --- |\n| alpha | 1 |\n| beta | 2 |",
        );
        let texts: Vec<String> = lines.iter().map(line_text).collect();
        let joined = texts.join("\n");
        assert!(joined.contains("Name │ Value"), "{texts:?}");
        assert!(joined.contains("alpha │ 1"), "{texts:?}");
        assert!(joined.contains("beta │ 2"), "{texts:?}");
        // The separator row (---) is consumed by the parser.
        assert!(!joined.contains("---"), "{texts:?}");
    }

    fn joined(lines: &[Line]) -> String {
        lines.iter().map(line_text).collect::<Vec<_>>().join("\n")
    }

    /// Build the server's transcript rows for a sequence of events, the way
    /// the daemon folds them before shipping over the WS transcript channel.
    fn server_rows(events: &[crate::acp::state::Event]) -> Vec<TranscriptRow> {
        let mut m = crate::acp::transcript::TranscriptModel::new();
        for (i, e) in events.iter().enumerate() {
            m.apply_event(i as u64 + 1, e);
        }
        m.rows().to_vec()
    }

    #[test]
    fn transcript_renders_elicitation_answers_as_user_rows() {
        use crate::acp::approvals::Nonce;
        use crate::acp::elicitations::{ElicitationAnswer, ElicitationOutcome};
        let mut t = AcpTranscript::new("s-1");
        t.server_rows = server_rows(&[crate::acp::state::Event::ElicitationResolved {
            nonce: Nonce("e-1".into()),
            outcome: ElicitationOutcome::Accepted,
            answers: vec![
                ElicitationAnswer {
                    question: "Proceed?".into(),
                    answer: "Yes".into(),
                },
                ElicitationAnswer {
                    question: "Mode".into(),
                    answer: "Fast".into(),
                },
            ],
        }]);
        let out = joined(&transcript_lines(&t, &Theme::default(), None));
        // Rendered as user turns: chevron gutter, no "you" label.
        assert!(out.contains("Proceed?: Yes"), "{out:?}");
        assert!(out.contains("Mode: Fast"), "{out:?}");
        assert!(!out.contains("you  ▸"), "{out:?}");
    }

    #[test]
    fn transcript_omits_approvals_entirely() {
        // Approvals are control state now: the transcript projection carries
        // no approval row (the gated tool card is a server row, and the
        // pending request lives in the modal shelf). A pending approval must
        // not leak its title / nonce into the transcript body.
        let mut t = AcpTranscript::new("s-1");
        t.pending_approvals.push(PendingApproval {
            nonce: "internal-pending".into(),
            title: "Read file".into(),
            kind: "read".into(),
            args: r#"{"path":"src/lib.rs"}"#.into(),
            destructive: false,
        });
        t.server_rows = server_rows(&[crate::acp::state::Event::AgentMessageChunk {
            text: "working on it".into(),
        }]);
        let out = joined(&transcript_lines(&t, &Theme::default(), None));
        assert!(out.contains("working on it"), "server row missing: {out:?}");
        assert!(!out.contains("Read file"), "approval leaked: {out:?}");
        assert!(!out.contains("internal-"), "nonce leaked: {out:?}");
    }

    #[test]
    fn edit_kind_renders_added_and_removed_diff_lines() {
        let row = tool_row(
            "edit",
            r#"{"file_path":"src/a.rs","old_string":"let x = 1;","new_string":"let x = 2;"}"#,
            None,
        );
        let out = joined(&render_tool_lines(&row, &Theme::default(), None));
        assert!(out.contains("src/a.rs"), "path missing: {out:?}");
        assert!(
            out.contains("- let x = 1;"),
            "removed line missing: {out:?}"
        );
        assert!(out.contains("+ let x = 2;"), "added line missing: {out:?}");
    }

    #[test]
    fn write_kind_renders_all_inserts_from_content() {
        let row = tool_row(
            "write",
            r#"{"file_path":"new.txt","content":"line one\nline two"}"#,
            None,
        );
        let out = joined(&render_tool_lines(&row, &Theme::default(), None));
        assert!(out.contains("new.txt"));
        assert!(out.contains("+ line one"), "{out:?}");
        assert!(out.contains("+ line two"), "{out:?}");
    }

    #[test]
    fn edit_diff_caps_at_budget_with_more_footer() {
        // 30 changed lines exceed TOOL_DIFF_MAX_LINES (20).
        let new_body: String = (0..30).map(|i| format!("line {i}\n")).collect();
        let args =
            serde_json::json!({ "file_path": "big.txt", "old_string": "", "new_string": new_body });
        let row = tool_row("edit", &args.to_string(), None);
        let lines = render_tool_lines(&row, &Theme::default(), None);
        let plus = lines
            .iter()
            .filter(|l| line_text(l).trim_start().starts_with("+ "))
            .count();
        assert_eq!(plus, TOOL_DIFF_MAX_LINES, "diff not capped: {plus}");
        assert!(
            joined(&lines).contains("+10 more diff lines"),
            "missing more-footer: {:?}",
            joined(&lines)
        );
    }

    #[test]
    fn successful_execute_collapses_to_command_summary() {
        let row = tool_row(
            "execute",
            r#"{"command":"ls -la"}"#,
            Some((true, "file_a\nfile_b")),
        );
        let out = joined(&render_tool_lines(&row, &Theme::default(), None));
        assert!(out.contains("✓ Tool · ls -la"), "summary missing: {out:?}");
        assert!(
            !out.contains("file_a"),
            "output should be collapsed: {out:?}"
        );
    }

    #[test]
    fn successful_read_collapses_to_path_summary() {
        let row = tool_row(
            "read",
            r#"{"path":"src/lib.rs"}"#,
            Some((true, "pub fn main() {}")),
        );
        let out = joined(&render_tool_lines(&row, &Theme::default(), None));
        assert!(out.contains("src/lib.rs"), "path missing: {out:?}");
        assert!(
            !out.contains("pub fn main()"),
            "content should be collapsed: {out:?}"
        );
    }

    #[test]
    fn delete_kind_renders_only_path() {
        let row = tool_row("delete", r#"{"path":"old.txt"}"#, Some((true, "")));
        let out = joined(&render_tool_lines(&row, &Theme::default(), None));
        assert!(out.contains("old.txt"), "path missing: {out:?}");
        // No diff gutters for a delete.
        assert!(!out.contains("+ "), "{out:?}");
        assert!(!out.contains("- "), "{out:?}");
    }

    fn path_roots() -> SessionPathRoots {
        SessionPathRoots {
            id: "s-1".into(),
            project_path: "/Users/me/.aoe/worktrees/feat".into(),
            main_repo_path: Some("/Users/me/repo".into()),
            workspace_repos: vec![crate::acp::session_paths::WorkspaceRepoRoot {
                name: "api".into(),
                source_path: "/Users/me/api".into(),
            }],
        }
    }

    #[test]
    fn edit_path_under_worktree_renders_repo_relative() {
        let row = tool_row(
            "edit",
            r#"{"file_path":"/Users/me/.aoe/worktrees/feat/src/a.rs","old_string":"a","new_string":"b"}"#,
            None,
        );
        let roots = path_roots();
        let out = joined(&render_tool_lines(&row, &Theme::default(), Some(&roots)));
        assert!(out.contains("src/a.rs"), "relative path missing: {out:?}");
        assert!(
            !out.contains("/Users/me/.aoe/worktrees/feat/src/a.rs"),
            "absolute path leaked: {out:?}"
        );
    }

    #[test]
    fn read_path_under_workspace_repo_renders_repo_prefixed() {
        let row = tool_row(
            "read",
            r#"{"path":"/Users/me/api/src/h.ts"}"#,
            Some((true, "export const h = 1;")),
        );
        let roots = path_roots();
        let out = joined(&render_tool_lines(&row, &Theme::default(), Some(&roots)));
        assert!(out.contains("api/src/h.ts"), "repo path missing: {out:?}");
        assert!(
            !out.contains("/Users/me/api/src/h.ts"),
            "absolute path leaked: {out:?}"
        );
    }

    #[test]
    fn delete_path_outside_roots_stays_absolute() {
        let row = tool_row("delete", r#"{"path":"/etc/hosts"}"#, Some((true, "")));
        let roots = path_roots();
        let out = joined(&render_tool_lines(&row, &Theme::default(), Some(&roots)));
        assert!(
            out.contains("/etc/hosts"),
            "absolute fallback missing: {out:?}"
        );
    }

    #[test]
    fn sibling_prefix_path_stays_absolute() {
        let row = tool_row(
            "read",
            r#"{"path":"/Users/me/repo_old/src/lib.rs"}"#,
            Some((true, "pub fn main() {}")),
        );
        let roots = path_roots();
        let out = joined(&render_tool_lines(&row, &Theme::default(), Some(&roots)));
        assert!(
            out.contains("/Users/me/repo_old/src/lib.rs"),
            "sibling path should stay absolute: {out:?}"
        );
    }

    #[test]
    fn format_tokens_matches_web_thresholds() {
        assert_eq!(format_tokens(842), "842");
        assert_eq!(format_tokens(1_000), "1.0k");
        assert_eq!(format_tokens(9_940), "9.9k");
        assert_eq!(format_tokens(12_300), "12k");
        assert_eq!(format_tokens(200_000), "200k");
        assert_eq!(format_tokens(1_250_000), "1.25M");
        assert_eq!(format_tokens(12_500_000), "12.5M");
    }

    #[test]
    fn format_usage_includes_percent_and_cost() {
        use crate::acp::state::UsageCost;
        let usage = SessionUsage {
            used: 12_300,
            size: 200_000,
            cost: Some(UsageCost {
                amount: 0.4231,
                currency: "USD".into(),
            }),
        };
        assert_eq!(format_usage(&usage), "12k/200k (6%) · $0.4231");
        let no_cost = SessionUsage {
            used: 100_000,
            size: 200_000,
            cost: None,
        };
        assert_eq!(format_usage(&no_cost), "100k/200k (50%)");
        let eur = SessionUsage {
            used: 1_000,
            size: 200_000,
            cost: Some(UsageCost {
                amount: 2.5,
                currency: "EUR".into(),
            }),
        };
        assert_eq!(format_usage(&eur), "1.0k/200k (1%) · 2.50 EUR");
    }

    #[test]
    fn usage_percent_survives_zero_size() {
        let usage = SessionUsage {
            used: 5,
            size: 0,
            cost: None,
        };
        assert_eq!(usage_percent(&usage), 0);
    }

    #[test]
    fn usage_percent_caps_at_100_when_used_exceeds_size() {
        // Some agents transiently report used > size (e.g. right before a
        // compaction lands); "105%" reads as a rendering bug (#2927).
        let usage = SessionUsage {
            used: 210_000,
            size: 200_000,
            cost: None,
        };
        assert_eq!(usage_percent(&usage), 100);
    }

    #[test]
    fn status_line_renders_usage_meter() {
        let mut state = test_state();
        state.transcript.usage = Some(SessionUsage {
            used: 12_300,
            size: 200_000,
            cost: None,
        });
        let dump = render_dump(&state, 80, 24);
        assert!(dump.contains("12k/200k (6%)"), "usage meter missing");
    }

    #[test]
    fn compaction_reminder_gating() {
        // (threshold, used, size, compacting, expected)
        let cases = [
            // Off by default: no threshold configured, never nudge.
            (None, 190_000, 200_000, false, false),
            // At and past the threshold both fire; equality counts.
            (Some(75), 150_000, 200_000, false, true),
            (Some(75), 190_000, 200_000, false, true),
            // One point under stays quiet.
            (Some(75), 148_000, 200_000, false, false),
            // Suppressed mid-compaction: the nudge would name the running job.
            (Some(75), 190_000, 200_000, true, false),
            // A zero-size window means the agent has not reported a real
            // window yet, so there is no percentage to compare.
            (Some(75), 0, 0, false, false),
            // Over-full windows are past any legal threshold.
            (Some(99), 210_000, 200_000, false, true),
        ];
        for (threshold, used, size, compacting, expected) in cases {
            let mut state = test_state();
            state.compaction_reminder_percent = threshold;
            state.transcript.compacting = compacting;
            state.transcript.usage = Some(SessionUsage {
                used,
                size,
                cost: None,
            });
            assert_eq!(
                compaction_reminder_due(&state),
                expected,
                "threshold={threshold:?} used={used} size={size} compacting={compacting}"
            );
        }

        // No snapshot at all: enabled but nothing to measure.
        let mut state = test_state();
        state.compaction_reminder_percent = Some(75);
        assert!(!compaction_reminder_due(&state));
    }

    #[test]
    fn status_line_renders_compaction_reminder() {
        let mut state = test_state();
        state.compaction_reminder_percent = Some(75);
        state.transcript.usage = Some(SessionUsage {
            used: 160_000,
            size: 200_000,
            cost: None,
        });
        let dump = render_dump(&state, 100, 24);
        assert!(dump.contains("/compact"), "reminder missing: {dump}");
    }

    #[test]
    fn execute_output_interprets_ansi_colors() {
        // Red "FAILED" via SGR: the escape bytes must not leak into the
        // rendered text, and the color must survive onto the span.
        let row = tool_row(
            "execute",
            r#"{"command":"cargo test"}"#,
            Some((false, "test result: \u{1b}[31mFAILED\u{1b}[0m. 1 failed")),
        );
        let lines = render_tool_lines(&row, &Theme::default(), None);
        let out = joined(&lines);
        assert!(!out.contains('\u{1b}'), "escape bytes leaked: {out:?}");
        assert!(out.contains("FAILED"), "text missing: {out:?}");
        let red_span = lines.iter().flat_map(|l| &l.spans).find(|s| {
            s.content.contains("FAILED") && s.style.fg == Some(ratatui::style::Color::Red)
        });
        assert!(red_span.is_some(), "red SGR color dropped: {lines:?}");
    }

    #[test]
    fn generic_output_interprets_ansi_colors() {
        let row = tool_row(
            "fetch",
            "https://example.com",
            Some((false, "\u{1b}[32m200 OK\u{1b}[0m")),
        );
        let out = joined(&render_tool_lines(&row, &Theme::default(), None));
        assert!(!out.contains('\u{1b}'), "escape bytes leaked: {out:?}");
        assert!(out.contains("200 OK"), "{out:?}");
    }

    #[test]
    fn plain_output_unchanged_by_ansi_path() {
        let lines = styled_output_lines("plain\ntext");
        assert_eq!(lines.len(), 2);
        assert_eq!(line_text(&lines[0]), "plain");
        assert_eq!(line_text(&lines[1]), "text");
    }

    #[test]
    fn running_unknown_kind_falls_back_to_generic_one_liner() {
        let row = tool_row("fetch", "https://example.com", None);
        let out = joined(&render_tool_lines(&row, &Theme::default(), None));
        // Generic body shows the raw args prefixed with `$ ` while running.
        assert!(out.contains("$ https://example.com"), "{out:?}");
    }

    #[test]
    fn edit_with_unparsable_args_falls_back_to_generic() {
        // Truncated JSON (16KB ingest cap can clip mid-object) must not
        // panic or vanish; it falls through to the generic renderer.
        let row = tool_row("edit", r#"{"file_path":"a.rs","old_str"#, None);
        let out = joined(&render_tool_lines(&row, &Theme::default(), None));
        assert!(out.contains("$ {\"file_path\""), "{out:?}");
    }

    fn mention_state(query: &str, files: &[&str]) -> StructuredViewState {
        use super::super::mention::index_files;
        use super::super::state::MentionSession;
        let mut state = test_state();
        state.focus = Focus::Composer;
        state.composer.insert_str(format!("@{query}"));
        state.file_index = FileIndex::Loaded {
            files: index_files(files.iter().map(|f| f.to_string()).collect()),
            truncated: false,
        };
        state.mention = Some(MentionSession::new(0));
        state
    }

    fn render_rows(state: &StructuredViewState, w: u16, h: u16, active: bool) -> Vec<String> {
        let theme = crate::tui::styles::load_theme_with_mode("empire", false);
        let backend = TestBackend::new(w, h);
        let mut terminal = Terminal::new(backend).expect("terminal");
        terminal
            .draw(|f| {
                render(f, f.area(), &theme, state, active);
            })
            .expect("draw");
        let buf = terminal.backend().buffer().clone();
        buf.content()
            .chunks(w as usize)
            .map(|row| row.iter().map(|cell| cell.symbol()).collect())
            .collect()
    }

    fn render_dump(state: &StructuredViewState, w: u16, h: u16) -> String {
        render_rows(state, w, h, true).concat()
    }

    #[test]
    fn composer_renders_as_prompt_rail_without_bottom_box() {
        let state = test_state();
        let rows = render_rows(&state, 60, 12, true);
        let prompt = rows
            .iter()
            .find(|row| row.contains("Message the agent"))
            .expect("prompt row");
        assert!(
            prompt.trim_start().starts_with('›') && prompt.contains("Message the agent"),
            "prompt rail missing: {prompt:?}"
        );
        assert!(
            !prompt.contains('╰'),
            "composer still has a box: {prompt:?}"
        );
        assert!(
            !prompt.contains('╯'),
            "composer still has a box: {prompt:?}"
        );
    }

    #[test]
    fn metadata_card_is_compact_and_transcript_is_unframed() {
        let mut state = test_state();
        state.transcript.session_title = Some("virtual-wardrobe".into());
        state.transcript.agent_name = Some("codex".into());
        state.transcript.current_mode = Some("yolo".into());
        state.path_roots = Some(SessionPathRoots {
            id: "s-1".into(),
            project_path: "/workspace/virtual-wardrobe".into(),
            main_repo_path: None,
            workspace_repos: Vec::new(),
        });
        state.transcript.server_rows = server_rows(&[
            crate::acp::state::Event::UserPromptSent {
                prompt_id: None,
                text: "Hello.".into(),
                attachments: Vec::new(),
            },
            crate::acp::state::Event::AgentMessageChunk {
                text: "What should we build?".into(),
            },
        ]);

        let rows = render_rows(&state, 80, 20, true);
        let card_right = rows[0]
            .chars()
            .position(|ch| ch == '╮')
            .expect("metadata card right edge");
        assert!(card_right < 79, "card still spans the viewport: {rows:?}");
        assert!(rows
            .iter()
            .any(|row| row.contains("Agent of Empires · codex")));
        assert!(rows.iter().any(|row| row.contains("virtual-wardrobe")));
        assert!(rows
            .iter()
            .any(|row| row.contains("/workspace/virtual-wardrobe")));
        assert!(rows.iter().any(|row| row.contains("permissions: yolo")));

        let prompt = rows
            .iter()
            .find(|row| row.contains("› Hello."))
            .expect("user turn");
        assert!(
            !prompt.starts_with('│'),
            "transcript kept a left frame: {prompt:?}"
        );
        assert!(
            !prompt.ends_with('│'),
            "transcript kept a right frame: {prompt:?}"
        );
        assert!(
            rows.iter()
                .any(|row| row.contains("• What should we build?")),
            "agent gutter missing: {rows:?}"
        );
    }

    #[test]
    fn inactive_header_and_prompt_keep_calm_affordances() {
        let state = test_state();
        let rows = render_rows(&state, 60, 12, false);
        assert!(
            rows[0].contains("○ s-1"),
            "preview marker missing: {rows:?}"
        );
        assert!(
            rows.iter().any(|row| row.contains("Press Enter to reply")),
            "entry hint missing: {rows:?}"
        );
    }

    #[test]
    fn render_shows_mention_picker_lists_daemon_files() {
        // Story 1: the open picker lists files from the (seeded) daemon
        // index. Empty query lists everything.
        let state = mention_state("", &["src/main.rs", "docs/readme.md"]);
        let dump = render_dump(&state, 80, 24);
        assert!(dump.contains("Files"), "picker title missing: {dump:?}");
        assert!(dump.contains("src/main.rs"), "file missing: {dump:?}");
        assert!(dump.contains("docs/readme.md"), "file missing: {dump:?}");
    }

    #[test]
    fn render_mention_picker_narrows_to_query() {
        // Story 1: as the query grows, the list narrows to matches only.
        let state = mention_state("src", &["src/main.rs", "zzz/other.md"]);
        let dump = render_dump(&state, 80, 24);
        assert!(dump.contains("src/main.rs"), "match missing: {dump:?}");
        assert!(!dump.contains("zzz/other.md"), "non-match leaked: {dump:?}");
    }

    #[test]
    fn render_cache_rebuilds_only_active_tail_block_during_streaming() {
        use crate::acp::state::Event;
        use crate::acp::transcript::TranscriptDelta;

        let mut state = test_state();
        let theme = crate::tui::styles::load_theme_with_mode("empire", false);
        let mut events = Vec::new();
        for i in 0..20 {
            events.push(Event::UserPromptSent {
                prompt_id: None,
                text: format!("prompt {i}"),
                attachments: Vec::new(),
            });
            events.push(Event::AgentMessageChunk {
                text: format!("**reply {i}** with `code`"),
            });
        }
        let rows = server_rows(&events);
        state.transcript.merge_server_rows(rows);

        // First render builds all 40 blocks and wraps all 40 blocks.
        let _ = render_rows(&state, 80, 24, true);
        let (builds_after_init, wraps_after_init) = {
            let c = state.render_cache.borrow();
            (c.block_builds, c.block_wraps)
        };
        assert_eq!(builds_after_init, 40);
        assert_eq!(wraps_after_init, 40);

        // Steady-state redraw (e.g. scroll or selection read without theme) does ZERO work.
        let _ = render_rows(&state, 80, 24, true);
        let _ = wrapped_transcript(&state, None, 80);
        {
            let c = state.render_cache.borrow();
            assert_eq!(
                c.block_builds, builds_after_init,
                "cache hit must not rebuild"
            );
            assert_eq!(c.block_wraps, wraps_after_init, "cache hit must not rewrap");
        }

        // Streaming a new chunk onto the tail message group rebuilds ONLY the 1 tail block!
        let mut tail_chunk = state.transcript.server_rows.last().unwrap().clone();
        tail_chunk.id = "msg-stream-999".into();
        tail_chunk.text = " more streaming text".into();
        state
            .transcript
            .apply_transcript_delta(TranscriptDelta::Append(tail_chunk));
        let _ = render_rows(&state, 80, 24, true);
        {
            let c = state.render_cache.borrow();
            assert_eq!(
                c.block_builds,
                builds_after_init + 1,
                "streaming must rebuild ONLY the active tail block"
            );
            assert_eq!(
                c.block_wraps,
                wraps_after_init + 1,
                "streaming must rewrap ONLY the active tail block"
            );
        }

        // Resizing width re-wraps blocks WITHOUT rebuilding logical Markdown blocks!
        {
            let mut c = state.render_cache.borrow_mut();
            c.ensure_updated(&state, Some(&theme), 60);
            assert_eq!(
                c.block_builds,
                builds_after_init + 1,
                "resize must not re-parse Markdown"
            );
            assert_eq!(c.block_wraps, wraps_after_init + 1 + 40);
        }
    }

    #[test]
    fn viewport_slicing_scrolls_past_u16_max_lines() {
        use crate::acp::state::Event;

        let mut state = test_state();
        // Build > 65,535 lines in a single user prompt to verify usize scroll lifts u16::MAX ceiling.
        let big: String = (0..70_000)
            .map(|i| format!("line-{i:05}"))
            .collect::<Vec<_>>()
            .join("\n");
        let rows = server_rows(&[Event::UserPromptSent {
            prompt_id: None,
            text: big,
            attachments: Vec::new(),
        }]);
        state.transcript.merge_server_rows(rows);

        // Stick to bottom (`usize::MAX`) must render the very last line (line-69999), not clamp at 65535.
        let dump = render_dump(&state, 60, 14);
        assert!(
            dump.contains("line-69999"),
            "scroll past u16::MAX failed to reach bottom: {dump:?}"
        );
        assert!(state.last_scroll_max.get() > u16::MAX as usize);
    }

    #[test]
    fn output_preview_slices_before_ansi_parse_and_reports_total_extra_lines() {
        // 30 lines where lines 0..12 have ANSI color and lines 12..30 have lots of extra text.
        let mut content = String::new();
        for i in 0..30 {
            content.push_str(&format!("\u{1b}[31mline-{i:02}\u{1b}[0m\n"));
        }
        let lines = output_preview_lines(Some((ToolOutcome::Error, &content)));
        // 12 preview lines + 1 "+18 more lines" footer.
        assert_eq!(lines.len(), TOOL_PREVIEW_MAX_LINES + 1);
        let text = joined(&lines);
        assert!(text.contains("line-00"));
        assert!(text.contains("line-11"));
        assert!(!text.contains("line-12"));
        assert!(
            text.contains("+18 more lines"),
            "expected +18 more footer: {text:?}"
        );
    }

    #[test]
    fn pane_render_cache_reuses_wrapped_lines_across_scrolls() {
        let mut state = test_state();
        state.focus = Focus::Pane;
        state.ingest_plugin_ui(
            serde_json::from_value(serde_json::json!({
                "entries": [{
                    "plugin_id": "gh", "slot": "pane", "id": "p", "session_id": "s-1",
                    "payload": {"title": "Checks", "blocks": [
                        {"kind": "heading", "text": "CI"},
                        {"kind": "note", "text": "all green"}
                    ]}
                }],
                "notifications": [],
            }))
            .expect("snapshot"),
        );

        let _ = render_rows(&state, 80, 24, true);
        assert_eq!(state.pane_render_cache.borrow().builds, 1);
        assert_eq!(state.pane_render_cache.borrow().wraps, 1);

        // Scrolling pane does not rebuild or rewrap!
        state.pane_scroll = 1;
        let _ = render_rows(&state, 80, 24, true);
        assert_eq!(state.pane_render_cache.borrow().builds, 1);
        assert_eq!(state.pane_render_cache.borrow().wraps, 1);
    }

    #[test]
    fn completed_ok_tool_caches_parsed_meta_and_skips_output_content() {
        use crate::acp::state::{Event, ToolCall};
        use chrono::Utc;

        let mut state = test_state();
        let rows = server_rows(&[
            Event::ToolCallStarted {
                tool_call: ToolCall {
                    id: "tc-edit".into(),
                    name: "Edit".into(),
                    kind: "edit".into(),
                    args_preview: r#"{"file_path":"/repo/src/lib.rs","old_string":"a\nb","new_string":"a\nc\nd"}"#.into(),
                    started_at: Utc::now(),
                    parent_tool_call_id: None,
                    memory_recall: None,
                    diffs: Vec::new(),
                },
            },
            Event::ToolCallCompleted {
                tool_call_id: "tc-edit".into(),
                is_error: false,
                content: "HUGE_IGNORED_OUTPUT_SENTINEL".into(),
                output: Vec::new(),
                completed_at: Utc::now(),
                async_subagent: false,
            },
        ]);
        state.transcript.merge_server_rows(rows);

        let dump = render_dump(&state, 80, 24);
        assert!(dump.contains("✓ Edit"), "compact summary missing: {dump:?}");
        assert!(dump.contains("/repo/src/lib.rs"), "path missing: {dump:?}");
        assert!(dump.contains("+2 -1"), "diff counts missing: {dump:?}");
        assert!(
            !dump.contains("HUGE_IGNORED_OUTPUT_SENTINEL"),
            "completed ok output must be skipped"
        );

        // CachedToolMeta stays populated and survives path_roots arrival without re-parsing.
        {
            let cache = state.render_cache.borrow();
            let meta = cache.blocks[0]
                .tool_meta
                .as_ref()
                .expect("tool_meta cached");
            assert_eq!(meta.raw_target.as_deref(), Some("/repo/src/lib.rs"));
            assert!(meta.target_is_path);
            assert_eq!(meta.diff_counts, (2, 1));
        }

        state.path_roots = Some(SessionPathRoots {
            id: "s-1".into(),
            project_path: "/repo".into(),
            main_repo_path: None,
            workspace_repos: Vec::new(),
        });
        let dump2 = render_dump(&state, 80, 24);
        assert!(
            dump2.contains("src/lib.rs"),
            "shortened path missing: {dump2:?}"
        );
        assert!(
            !dump2.contains("/repo/src/lib.rs"),
            "raw path leaked: {dump2:?}"
        );
        assert!(
            dump2.contains("+2 -1"),
            "cached diff counts preserved: {dump2:?}"
        );
    }
}
