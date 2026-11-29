//! Preview panel component

use std::cell::RefCell;
use std::path::{Path, PathBuf};
use std::time::Duration;

use ansi_to_tui::IntoText;
use ratatui::prelude::*;
use ratatui::widgets::*;

use crate::session::Instance;
use crate::tui::styles::Theme;

/// Light value type the renderers consume in place of a raw `&str`.
/// The caller is expected to hand over the cached parse from
/// `PreviewCache::ensure_parsed`; we then read it directly for the
/// actual render.
///
/// Passing a pre-parsed `Text` is the whole point of the
/// optimisation: it lets the cache update once per content change
/// rather than re-running the full `ansi-to-tui` pipeline on every
/// frame. See `PreviewCache::ensure_parsed` for the parse-and-cache
/// contract.
pub struct CachedPreview<'a> {
    /// `None` means the source `content` was empty (no pane bytes
    /// yet, or just cleared); callers render their own placeholder.
    pub text: Option<&'a Text<'static>>,
}

impl<'a> CachedPreview<'a> {
    pub fn from_text(text: Option<&'a Text<'static>>) -> Self {
        Self { text }
    }
}

/// Row count of the Agent-view info header (profile/tool, path, status,
/// optional sandbox line, optional worktree block) for `instance`.
///
/// Exposed at the module level so callers outside `Preview::render_with_cache`
/// can compute the same split. In particular, the live-send sync resize
/// in `HomeView::finalize_live_send_resize` needs to size the tmux pane
/// to the OUTPUT portion, not the full inner. The output portion is
/// `inner.height - agent_info_height(inst) - 1`: subtract the info
/// header, then subtract one more row for the inner ` Output ` banner
/// that `render_output_cached` draws on top of the output sub-rect (a
/// `Borders::TOP` block consumes one row). If the agent renders into a
/// taller pane than the visible output area, the top of its output gets
/// clipped on every frame and the user sees content shifted up.
pub fn agent_info_height(instance: &Instance) -> u16 {
    let base: u16 = 3; // profile+tool / path / status
    let ssh_lines: u16 = if instance.is_ssh() { 1 } else { 0 };
    let sandbox_lines: u16 = if instance.is_sandboxed() { 1 } else { 0 };
    if let Some(wt) = instance.worktree_info.as_ref() {
        // blank + header + branch + main (+ optional base)
        let base_branch_line: u16 = if wt.base_branch.is_some() { 1 } else { 0 };
        base + ssh_lines + sandbox_lines + 4 + base_branch_line
    } else {
        base + ssh_lines + sandbox_lines
    }
}

/// Row count of the Terminal-view (and Tool-view) info header
/// (title / optional host / path / status, plus one optional sandbox row) for
/// `instance`.
///
/// Symmetric with [`agent_info_height`]: the live-send sync resize
/// against a terminal target needs the OUTPUT portion of the preview
/// pane, which is `inner.height - terminal_info_height(inst) - 1`
/// (info header + one row for the inner ` Terminal Output ` banner).
pub fn terminal_info_height(instance: &Instance) -> u16 {
    let base: u16 = 3; // title / path / status
    let ssh_lines: u16 = if instance.is_ssh() { 1 } else { 0 };
    let sandbox_lines: u16 = if instance.sandbox_info.as_ref().is_some_and(|s| s.enabled) {
        1
    } else {
        0
    };
    base + ssh_lines + sandbox_lines
}

/// The geometry of the preview body, computed once so every consumer agrees on
/// where the output goes and how many rows it spans.
///
/// Historically the info-header / banner / output split was re-derived
/// independently in the renderers (`Layout` + `Borders`), in `render_preview`
/// (for the tmux pane size and the scroll clamp), and in the live `[offset/max]`
/// footer. Each derivation drifted by a row at some point, which is the bug
/// #1521, #1570, and #1604 each chased in turn. `PreviewLayout::compute` is the
/// single definition; `output.height` is THE visible-row count. Anyone needing
/// preview geometry calls this rather than re-counting rows.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct PreviewLayout {
    /// The info-header rect, present iff the header is shown (header toggle on
    /// and the viewport is not compact).
    pub info: Option<Rect>,
    /// The inner ` Output ` / ` Terminal Output ` banner row, present exactly
    /// when `info` is (it visually separates the header from the body).
    pub banner: Option<Rect>,
    /// Where captured agent/terminal output paints. `output.height` is the
    /// authoritative visible-row count for scrolling and pane sizing.
    pub output: Rect,
}

impl PreviewLayout {
    /// Split `area` (the preview block's inner rect) into header / banner /
    /// output. With the header hidden (toggle off) or the viewport compact, the
    /// output claims the whole `area` and there is no banner. Otherwise the
    /// header takes the top `info_height` rows, a one-row banner follows, and
    /// the output gets the rest, clamped so a pane shorter than that chrome
    /// yields a zero-height output instead of underflowing.
    pub(crate) fn compute(area: Rect, compact: bool, show_info: bool, info_height: u16) -> Self {
        if compact || !show_info {
            return Self {
                info: None,
                banner: None,
                output: area,
            };
        }
        let chrome = info_height.saturating_add(1).min(area.height);
        let info_h = info_height.min(area.height);
        let info = Rect {
            x: area.x,
            y: area.y,
            width: area.width,
            height: info_h,
        };
        // The banner row only exists when the pane had room for it on top of
        // the header (i.e. `chrome` reached `info_height + 1`).
        let banner = if chrome > info_h {
            Some(Rect {
                x: area.x,
                y: area.y.saturating_add(info_h),
                width: area.width,
                height: 1,
            })
        } else {
            None
        };
        let output = Rect {
            x: area.x,
            y: area.y.saturating_add(chrome),
            width: area.width,
            height: area.height.saturating_sub(chrome),
        };
        Self {
            info: Some(info),
            banner,
            output,
        }
    }
}

pub struct Preview;

impl Preview {
    #[allow(clippy::too_many_arguments)]
    pub fn render_terminal_preview(
        frame: &mut Frame,
        area: Rect,
        instance: &Instance,
        terminal_running: bool,
        cached_output: CachedPreview<'_>,
        scroll_offset: u16,
        theme: &Theme,
        compact: bool,
        show_info: bool,
    ) {
        if area.width == 0 || area.height == 0 {
            return;
        }
        // One source of truth for the header / banner / output split. Compact
        // viewports and the hidden-header toggle both collapse to "output owns
        // the whole area" inside `PreviewLayout::compute`, symmetric with the
        // Structured view's `render_with_cache`.
        let layout =
            PreviewLayout::compute(area, compact, show_info, terminal_info_height(instance));

        if let Some(info_area) = layout.info {
            // Minimal info for terminal view.
            let (status_text, status_style) = if terminal_running {
                (
                    " ● Running ",
                    Style::default()
                        .fg(theme.terminal_active)
                        .bg(theme.pill_bg())
                        .bold(),
                )
            } else {
                ("○ Not started", Style::default().fg(theme.dimmed))
            };
            let display_path = if instance.is_ssh() {
                instance.project_path.clone()
            } else {
                shorten_path(&instance.project_path)
            };
            let mut info_lines = vec![Line::from(vec![
                Span::styled("Title:   ", Style::default().fg(theme.dimmed)),
                Span::styled(&instance.title, Style::default().fg(theme.text).bold()),
            ])];
            if let Some(display_host) = instance.ssh_display_host() {
                info_lines.push(Line::from(vec![
                    Span::styled("Host:    ", Style::default().fg(theme.dimmed)),
                    Span::styled(
                        format!(" {display_host} "),
                        Style::default().fg(theme.accent).bg(theme.pill_bg()).bold(),
                    ),
                ]));
            }
            info_lines.extend([
                Line::from(vec![
                    Span::styled("Path:    ", Style::default().fg(theme.dimmed)),
                    Span::styled(display_path, Style::default().fg(theme.secondary_text())),
                ]),
                Line::from(vec![
                    Span::styled("Status:  ", Style::default().fg(theme.dimmed)),
                    Span::styled(status_text, status_style),
                ]),
            ]);
            if let Some(sandbox) = &instance.sandbox_info {
                if sandbox.enabled {
                    info_lines.push(Line::from(vec![
                        Span::styled("Sandbox: ", Style::default().fg(theme.dimmed)),
                        Span::styled(
                            format!(" {} ", sandbox.container_name),
                            Style::default()
                                .fg(theme.sandbox)
                                .bg(theme.pill_bg())
                                .bold(),
                        ),
                    ]));
                }
            }
            frame.render_widget(Paragraph::new(info_lines), info_area);
        }

        // `output.height` is the authoritative visible-row count; no separate
        // banner subtraction (that lives entirely in `PreviewLayout::compute`).
        let visible_height = layout.output.height as usize;
        // Use the pre-parsed cache when the terminal is up; suppress
        // it otherwise so the "press Enter to start terminal" hint
        // can take the inner area instead of a stale capture.
        let parsed_output = if terminal_running {
            cached_output.text
        } else {
            None
        };
        let line_count = parsed_output.map_or(0, |t| t.lines.len());

        // The inner ` Terminal Output ` banner is present exactly when the info
        // section is (see `PreviewLayout`): with it hidden the outer block title
        // already names the view and the scroll indicator is hoisted there by
        // the caller, so the body claims the freed row.
        if let Some(banner) = layout.banner {
            let mut block = Block::default()
                .borders(Borders::TOP)
                .border_style(Style::default().fg(theme.chrome_border()))
                .title(" Terminal Output ")
                .title_style(Style::default().fg(theme.hint).bold());
            if let Some(indicator) =
                format_scroll_indicator(line_count, visible_height, scroll_offset)
            {
                block = block.title_top(
                    Line::from(indicator).right_aligned().style(
                        Style::default()
                            .fg(theme.help_key)
                            .bg(theme.pill_bg())
                            .bold(),
                    ),
                );
            }
            frame.render_widget(block, banner_block_area(layout.output, banner));
        }

        let inner = layout.output;
        if !terminal_running {
            let line = Line::from(vec![
                Span::styled("Press ", Style::default().fg(theme.dimmed)),
                Span::styled(
                    " Enter ",
                    Style::default()
                        .fg(theme.help_key)
                        .bg(theme.keycap_bg())
                        .bold(),
                ),
                Span::styled(" to start terminal", Style::default().fg(theme.dimmed)),
            ]);
            render_centered_hint(frame, inner, line);
        } else if let Some(output_text) = parsed_output {
            render_scrolled_output(
                frame,
                inner,
                output_text,
                line_count,
                visible_height,
                scroll_offset,
                Style::default().fg(theme.text),
            );
        } else {
            let line = Line::from(Span::styled(
                "No output available",
                Style::default().fg(theme.dimmed),
            ));
            render_centered_hint(frame, inner, line);
        }
    }

    #[allow(clippy::too_many_arguments)]
    pub fn render_with_cache(
        frame: &mut Frame,
        area: Rect,
        instance: &Instance,
        cached_output: CachedPreview<'_>,
        scroll_offset: u16,
        theme: &Theme,
        idle_decay_window: Duration,
        compact: bool,
        show_info: bool,
    ) {
        if area.width == 0 || area.height == 0 {
            return;
        }
        // One source of truth for the split. With the header hidden or the
        // viewport compact, `PreviewLayout::compute` returns `info: None` /
        // `banner: None` and the output claims the whole pane (the outer block
        // already says "Preview", so an inner banner would be redundant chrome).
        let layout = PreviewLayout::compute(area, compact, show_info, agent_info_height(instance));
        if let Some(info_area) = layout.info {
            Self::render_info(frame, info_area, instance, theme, idle_decay_window);
        }
        Self::render_output_cached(
            frame,
            layout.output,
            layout.banner,
            instance,
            cached_output,
            scroll_offset,
            theme,
        );
    }

    pub(crate) fn render_info(
        frame: &mut Frame,
        area: Rect,
        instance: &Instance,
        theme: &Theme,
        idle_decay_window: Duration,
    ) {
        let mut info_lines = Vec::new();

        // Profile and Tool on the same row to save vertical space
        let mut profile_tool_spans = Vec::new();
        if !instance.source_profile.is_empty() {
            profile_tool_spans.push(Span::styled("Profile: ", Style::default().fg(theme.dimmed)));
            profile_tool_spans.push(Span::styled(
                format!(" {} ", instance.source_profile),
                Style::default().fg(theme.title).bg(theme.pill_bg()).bold(),
            ));
            profile_tool_spans.push(Span::styled(
                "  ·  ",
                Style::default().fg(theme.chrome_border()),
            ));
        }
        profile_tool_spans.push(Span::styled("Tool: ", Style::default().fg(theme.dimmed)));
        profile_tool_spans.push(Span::styled(
            format!(" {} ", instance.tool),
            Style::default().fg(theme.accent).bg(theme.pill_bg()).bold(),
        ));
        info_lines.push(Line::from(profile_tool_spans));

        let (status_text, status_color, status_pill) = if instance.is_shown_dormant() {
            // A dormant (idle-reaped, resumable) structured worker reads
            // "Dormant" in dim amber, distinct from a deliberate Stop or a
            // live Idle. See #2250.
            ("⠶ Dormant", theme.dormant(), false)
        } else {
            match instance.status {
                crate::session::Status::Running => (" ● Running ", theme.running, true),
                crate::session::Status::Waiting => (" ◐ Waiting ", theme.waiting, true),
                crate::session::Status::Idle => (
                    "○ Idle",
                    theme.idle_color_at_age(instance.idle_age(), idle_decay_window),
                    false,
                ),
                crate::session::Status::Unknown => ("○ Unknown", theme.waiting, false),
                crate::session::Status::Stopped => ("○ Stopped", theme.dimmed, false),
                crate::session::Status::Error => (" ✕ Error ", theme.error, true),
                crate::session::Status::Starting => ("◌ Starting", theme.dimmed, false),
                crate::session::Status::Deleting => ("✕ Deleting", theme.waiting, false),
                crate::session::Status::Creating => (" ◌ Creating ", theme.accent, true),
            }
        };
        let status_span = if status_pill {
            Span::styled(
                status_text,
                Style::default().fg(status_color).bg(theme.pill_bg()).bold(),
            )
        } else {
            Span::styled(status_text, Style::default().fg(status_color))
        };

        if let Some(display_host) = instance.ssh_display_host() {
            let mut host_spans = vec![
                Span::styled("Host:    ", Style::default().fg(theme.dimmed)),
                Span::styled(
                    format!(" {display_host} "),
                    Style::default().fg(theme.accent).bg(theme.pill_bg()).bold(),
                ),
            ];
            if instance.ssh_info.as_ref().is_some_and(|s| s.remote_tmux) {
                host_spans.push(Span::styled(
                    "  (remote tmux)",
                    Style::default().fg(theme.dimmed),
                ));
            }
            info_lines.push(Line::from(host_spans));
        }

        let display_path = if instance.is_ssh() {
            instance.project_path.clone()
        } else {
            shorten_path(&instance.project_path)
        };
        info_lines.extend([
            Line::from(vec![
                Span::styled("Path:    ", Style::default().fg(theme.dimmed)),
                Span::styled(display_path, Style::default().fg(theme.secondary_text())),
            ]),
            Line::from(vec![
                Span::styled("Status:  ", Style::default().fg(theme.dimmed)),
                status_span,
            ]),
        ]);

        // Add sandbox information if present
        if let Some(sandbox) = &instance.sandbox_info {
            if sandbox.enabled {
                info_lines.push(Line::from(vec![
                    Span::styled("Sandbox: ", Style::default().fg(theme.dimmed)),
                    Span::styled(
                        format!(" {} ", sandbox.container_name),
                        Style::default()
                            .fg(theme.sandbox)
                            .bg(theme.pill_bg())
                            .bold(),
                    ),
                ]));
            }
        }

        // Add worktree information if present
        if let Some(wt_info) = &instance.worktree_info {
            info_lines.push(Line::from(""));
            info_lines.push(Line::from(vec![
                Span::styled("──", Style::default().fg(theme.chrome_border())),
                Span::styled(" Worktree ", Style::default().fg(theme.hint).bold()),
                Span::styled("────────────", Style::default().fg(theme.chrome_border())),
            ]));
            info_lines.push(Line::from(vec![
                Span::styled("Branch:  ", Style::default().fg(theme.dimmed)),
                Span::styled(
                    format!(" {} ", wt_info.branch),
                    Style::default().fg(theme.branch).bg(theme.pill_bg()).bold(),
                ),
            ]));
            info_lines.push(Line::from(vec![
                Span::styled("Main:    ", Style::default().fg(theme.dimmed)),
                Span::styled(
                    shorten_path(&wt_info.main_repo_path),
                    Style::default().fg(theme.secondary_text()),
                ),
            ]));
            if let Some(base) = wt_info.base_branch.as_deref() {
                info_lines.push(Line::from(vec![
                    Span::styled("Base:    ", Style::default().fg(theme.dimmed)),
                    Span::styled(
                        format!(" {base} "),
                        Style::default().fg(theme.branch).bg(theme.pill_bg()),
                    ),
                ]));
            }
        }

        let paragraph = Paragraph::new(info_lines);
        frame.render_widget(paragraph, area);
    }

    fn render_output_cached(
        frame: &mut Frame,
        output: Rect,
        banner: Option<Rect>,
        instance: &Instance,
        cached_output: CachedPreview<'_>,
        scroll_offset: u16,
        theme: &Theme,
    ) {
        // `output.height` is the visible-row count straight from `PreviewLayout`;
        // there is no banner subtraction here (the banner, when present, sits in
        // its own row above `output`).
        let visible_height = output.height as usize;
        // The error path below returns early, so by the time we use
        // `parsed_output` for the output Paragraph the error case has
        // been handled. Until then `parsed_output` is just the cached
        // parse passed in by the caller (renamed for readability).
        let parsed_output = cached_output.text;
        let line_count = parsed_output.map_or(0, |t| t.lines.len());

        // The inner ` Output ` banner is drawn only when `PreviewLayout` gave us
        // a banner row (info header shown, non-compact). The outer block already
        // names the session when it's hidden, so the body claims the freed row.
        if let Some(banner) = banner {
            let mut block = Block::default()
                .borders(Borders::TOP)
                .border_style(Style::default().fg(theme.chrome_border()))
                .title(" Output ")
                .title_style(Style::default().fg(theme.hint).bold());
            if let Some(indicator) =
                format_scroll_indicator(line_count, visible_height, scroll_offset)
            {
                block = block.title_top(
                    Line::from(indicator).right_aligned().style(
                        Style::default()
                            .fg(theme.help_key)
                            .bg(theme.pill_bg())
                            .bold(),
                    ),
                );
            }
            frame.render_widget(block, banner_block_area(output, banner));
        }
        let inner = output;
        if inner.width == 0 || inner.height == 0 {
            return;
        }

        if let Some(error) = &instance.last_error {
            let mut error_lines: Vec<Line> = vec![
                Line::from(Span::styled(
                    "Error:",
                    Style::default().fg(theme.error).bold(),
                )),
                Line::from(""),
            ];
            for line in error.split('\n') {
                error_lines.push(Line::from(Span::styled(
                    line,
                    Style::default().fg(theme.error),
                )));
            }
            let paragraph = Paragraph::new(error_lines).wrap(Wrap { trim: false });
            frame.render_widget(paragraph, inner);
            return;
        }

        if let Some(output_text) = parsed_output {
            render_scrolled_output(
                frame,
                inner,
                output_text,
                line_count,
                visible_height,
                scroll_offset,
                Style::default().fg(theme.text),
            );
        } else {
            let line = Line::from(Span::styled(
                "No output available",
                Style::default().fg(theme.dimmed),
            ));
            render_centered_hint(frame, inner, line);
        }
    }
}

/// Default bottom pill badge shown over a persisted last-screen snapshot when a
/// session is stopped or its backing pane is gone.
pub const STOPPED_SNAPSHOT_BADGE: &str = " Last screen · Enter to resume conversation ";

/// Subtle bottom pill badge shown over a persisted last-screen snapshot while a
/// cold-starting or resuming pane is still booting its first live frame.
pub const STARTING_SNAPSHOT_BADGE: &str = " Resuming conversation… ";

/// Split an output rect into `(body, pill_row)` for snapshot previews. When the
/// pane has at least 2 rows, the bottom row holds the calm resume pill while
/// the rows above display the tail of the last conversation screen; a 1-row
/// pane gives the single row to the pill so the user still gets the cue.
pub(crate) fn snapshot_pill_split(output: Rect) -> (Rect, Option<Rect>) {
    if output.width == 0 || output.height == 0 {
        return (output, None);
    }
    if output.height == 1 {
        return (
            Rect {
                x: output.x,
                y: output.y,
                width: output.width,
                height: 0,
            },
            Some(output),
        );
    }
    let body = Rect {
        x: output.x,
        y: output.y,
        width: output.width,
        height: output.height - 1,
    };
    let pill = Rect {
        x: output.x,
        y: output.y.saturating_add(output.height - 1),
        width: output.width,
        height: 1,
    };
    (body, Some(pill))
}

/// Render a persisted last-screen ANSI snapshot for a stopped or cold-starting
/// session with a subtle status pill on the bottom row so the user immediately
/// sees their last conversation instead of an empty placeholder box.
#[allow(clippy::too_many_arguments)]
pub fn render_snapshot_preview(
    frame: &mut Frame,
    area: Rect,
    instance: &Instance,
    cached_snapshot: CachedPreview<'_>,
    scroll_offset: u16,
    badge: &str,
    theme: &Theme,
    idle_decay_window: Duration,
    compact: bool,
    show_info: bool,
) {
    if area.width == 0 || area.height == 0 {
        return;
    }
    let layout = PreviewLayout::compute(area, compact, show_info, agent_info_height(instance));
    if let Some(info_area) = layout.info {
        Preview::render_info(frame, info_area, instance, theme, idle_decay_window);
    }

    let parsed_output = cached_snapshot.text;
    let line_count = parsed_output.map_or(0, |t| t.lines.len());
    let (body, pill_row) = snapshot_pill_split(layout.output);
    let visible_height = body.height as usize;

    if let Some(banner) = layout.banner {
        let mut block = Block::default()
            .borders(Borders::TOP)
            .border_style(Style::default().fg(theme.chrome_border()))
            .title(" Last Screen ")
            .title_style(Style::default().fg(theme.dimmed).bold());
        if let Some(indicator) = format_scroll_indicator(line_count, visible_height, scroll_offset)
        {
            block = block.title_top(
                Line::from(indicator).right_aligned().style(
                    Style::default()
                        .fg(theme.help_key)
                        .bg(theme.pill_bg())
                        .bold(),
                ),
            );
        }
        frame.render_widget(block, banner_block_area(layout.output, banner));
    }

    if body.width > 0 && body.height > 0 {
        if let Some(output_text) = parsed_output {
            render_scrolled_output(
                frame,
                body,
                output_text,
                line_count,
                visible_height,
                scroll_offset,
                Style::default().fg(theme.secondary_text()),
            );
        }
    }

    if let Some(pill) = pill_row {
        let label = Line::from(Span::styled(
            badge,
            Style::default().fg(theme.accent).bg(theme.pill_bg()).bold(),
        ));
        frame.render_widget(Paragraph::new(label).alignment(Alignment::Center), pill);
    }
}

/// Render a calm single-line placeholder gently centered inside an output pane
/// so empty states float cleanly instead of pinning against the top separator.
fn render_centered_hint(frame: &mut Frame, area: Rect, line: Line<'_>) {
    if area.width == 0 || area.height == 0 {
        return;
    }
    let top_pad = area.height.saturating_sub(1) / 3;
    let target = Rect {
        x: area.x,
        y: area.y.saturating_add(top_pad),
        width: area.width,
        height: area.height.saturating_sub(top_pad),
    };
    frame.render_widget(Paragraph::new(line).alignment(Alignment::Center), target);
}

/// The `Borders::TOP` block that draws the ` Output ` / ` Terminal Output `
/// banner. It spans the banner row plus the whole output body so its single top
/// border lands on the banner row and `block.inner()` coincides exactly with
/// `output`. Built from `PreviewLayout`'s `output` + `banner` rects so the
/// banner can never be sized independently of the body it caps.
fn banner_block_area(output: Rect, banner: Rect) -> Rect {
    Rect {
        x: output.x,
        y: banner.y,
        width: output.width,
        height: output.height.saturating_add(1),
    }
}

/// Pick the row offset passed to `Paragraph::scroll`. Zero user offset shows
/// the bottom of the cached pane (live-follow). A positive offset scrolls the
/// same number of lines back, saturating at the top of the capture.
///
/// Exposed at crate visibility so the preview drag-select code can map a
/// screen row to the absolute content line under it: the value returned here
/// is the index of the parsed-text line painted on the output pane's top row,
/// so `first_line + (screen_row - pane.y)` is the line beneath any cell.
pub(crate) fn compute_scroll(line_count: usize, visible_height: usize, user_offset: u16) -> u16 {
    if line_count <= visible_height {
        return 0;
    }
    let bottom = (line_count - visible_height).min(u16::MAX as usize) as u16;
    bottom.saturating_sub(user_offset)
}

/// The half-open range of line indices `[top, end)` that a `visible_height`
/// viewport shows at `scroll_offset` into a `line_count`-line snapshot. Pure so
/// the slice math is unit-tested without a `Frame`.
pub(crate) fn visible_line_range(
    line_count: usize,
    visible_height: usize,
    scroll_offset: u16,
) -> (usize, usize) {
    let top = (compute_scroll(line_count, visible_height, scroll_offset) as usize).min(line_count);
    let end = top.saturating_add(visible_height).min(line_count);
    (top, end)
}

/// Render only the visible window of `text` directly into `frame`'s buffer.
///
/// `Paragraph::new(text).scroll((n, 0))` clones and lays out the whole parsed
/// `Text` every frame, and building a temporary `Vec<Line>` + per-line
/// `Vec<Span>` still allocates O(visible) vectors per frame at 60fps. Painting
/// each visible `&Line` directly via `Widget::render` onto its 1-row `Rect`
/// after setting the base pane style keeps every frame O(visible) with zero
/// heap allocations while preserving alignment, line/span styles, and width
/// clipping.
fn render_scrolled_output(
    frame: &mut Frame,
    area: Rect,
    text: &Text<'static>,
    line_count: usize,
    visible_height: usize,
    scroll_offset: u16,
    style: Style,
) {
    if area.width == 0 || area.height == 0 || visible_height == 0 {
        return;
    }
    let actual_count = line_count.min(text.lines.len());
    let (top, end) = visible_line_range(actual_count, visible_height, scroll_offset);
    if top >= end {
        return;
    }
    let buf = frame.buffer_mut();
    buf.set_style(area, style);
    let max_rows = (area.height as usize).min(end - top);
    for (row_idx, line) in text.lines[top..top + max_rows].iter().enumerate() {
        let row_area = Rect {
            x: area.x,
            y: area.y.saturating_add(row_idx as u16),
            width: area.width,
            height: 1,
        };
        line.render(row_area, buf);
    }
}

/// Render a tmux-style ` [offset/max] ` indicator when the user has scrolled
/// back. Returns `None` while live-following or when the content fits in view.
pub fn format_scroll_indicator(
    line_count: usize,
    visible_height: usize,
    user_offset: u16,
) -> Option<String> {
    if user_offset == 0 || line_count <= visible_height {
        return None;
    }
    let max_offset = (line_count - visible_height).min(u16::MAX as usize) as u16;
    let clamped = user_offset.min(max_offset);
    Some(format!(" [{}/{}] ", clamped, max_offset))
}

/// Parse a captured ANSI string into a ratatui `Text`.
///
/// Visible at the module level so `PreviewCache::ensure_parsed` can
/// call it from `src/tui/home/mod.rs` to drive the cache.
///
/// Fast paths avoid avoidable allocations and parsing work:
/// 1. Empty strings return an empty `Text` with zero allocations.
/// 2. Plain text without ESC (`0x1b`) or CR (`\r`) bypasses `ansi-to-tui`'s
///    nom escape parser and builds lines directly.
/// 3. ANSI text without ST-terminated OSC (`\x1b]` + `\x1b\\`) skips
///    `strip_osc_st`, avoiding a full capture-sized `String` copy on every
///    pane update.
pub fn parse_output_text(content: &str) -> Text<'static> {
    if content.is_empty() {
        return Text::from(Line::default());
    }
    let bytes = content.as_bytes();
    if !bytes.contains(&0x1b) && !bytes.contains(&b'\r') {
        let lines = content
            .lines()
            .map(|line| {
                if line.is_empty() {
                    Line::default()
                } else {
                    Line::raw(line.to_owned())
                }
            })
            .collect::<Vec<_>>();
        return Text::from(lines);
    }
    if content.contains("\x1b]") && content.contains("\x1b\\") {
        let cleaned = crate::tmux::utils::strip_osc_st(content);
        cleaned.into_text().unwrap_or_else(|_| Text::from(cleaned))
    } else {
        content
            .into_text()
            .unwrap_or_else(|_| Text::from(content.to_owned()))
    }
}

const SHORTEN_PATH_CACHE_CAP: usize = 64;
type ShortenPathCacheEntry = ((Option<PathBuf>, String), String);

thread_local! {
    /// Small per-thread cache for `shorten_path` keyed by `(home_dir, raw_path)`
    /// so rendering the info header at 60fps never performs repeated
    /// `canonicalize()` / `realpath()` filesystem syscalls per frame.
    static SHORTEN_PATH_CACHE: RefCell<Vec<ShortenPathCacheEntry>> =
        const { RefCell::new(Vec::new()) };
    /// Cached canonicalized home directory keyed by raw `dirs::home_dir()`.
    static CANONICAL_HOME_CACHE: RefCell<Option<(PathBuf, Option<PathBuf>)>> =
        const { RefCell::new(None) };
}

fn canonicalize_home_cached(home: &Path) -> Option<PathBuf> {
    CANONICAL_HOME_CACHE.with(|cell| {
        let mut guard = cell.borrow_mut();
        if let Some((cached_raw, cached_canon)) = guard.as_ref() {
            if cached_raw == home {
                return cached_canon.clone();
            }
        }
        let canon = home.canonicalize().ok();
        *guard = Some((home.to_path_buf(), canon.clone()));
        canon
    })
}

fn shorten_path_uncached(path: &str, home: Option<&Path>) -> String {
    if let Some(home) = home {
        if let Some(canonical_home) = canonicalize_home_cached(home) {
            if let Ok(canonical_path) = Path::new(path).canonicalize() {
                let path_str = canonical_path.to_string_lossy();
                if let Some(home_str) = canonical_home.to_str() {
                    if let Some(stripped) = path_str.strip_prefix(home_str) {
                        return format!("~{}", stripped);
                    }
                }
                return path_str.into_owned();
            }
        }

        if let Some(home_str) = home.to_str() {
            if let Some(stripped) = path.strip_prefix(home_str) {
                return format!("~{}", stripped);
            }
        }
    }
    path.to_string()
}

fn shorten_path(path: &str) -> String {
    if path.is_empty() {
        return String::new();
    }
    let home = dirs::home_dir();
    SHORTEN_PATH_CACHE.with(|cache| {
        let mut cache = cache.borrow_mut();
        if let Some((_, cached)) = cache
            .iter()
            .find(|((cached_home, cached_path), _)| cached_home == &home && cached_path == path)
        {
            return cached.clone();
        }
        let shortened = shorten_path_uncached(path, home.as_deref());
        if cache.len() >= SHORTEN_PATH_CACHE_CAP {
            cache.remove(0);
        }
        cache.push(((home, path.to_string()), shortened.clone()));
        shortened
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_shorten_path_with_home() {
        if let Some(home) = dirs::home_dir() {
            if let Some(home_str) = home.to_str() {
                let path = format!("{}/projects/myapp", home_str);
                let shortened = shorten_path(&path);
                assert_eq!(shortened, "~/projects/myapp");
            }
        }
    }

    #[test]
    fn test_shorten_path_without_home_prefix() {
        let path = "/tmp/some/path";
        let shortened = shorten_path(path);
        assert_eq!(shortened, "/tmp/some/path");
    }

    #[test]
    fn test_shorten_path_exact_home() {
        if let Some(home) = dirs::home_dir() {
            if let Some(home_str) = home.to_str() {
                let shortened = shorten_path(home_str);
                assert_eq!(shortened, "~");
            }
        }
    }

    #[test]
    fn test_shorten_path_relative() {
        let path = "relative/path";
        let shortened = shorten_path(path);
        assert_eq!(shortened, "relative/path");
    }

    #[test]
    fn test_shorten_path_empty() {
        let path = "";
        let shortened = shorten_path(path);
        assert_eq!(shortened, "");
    }

    #[test]
    fn test_shorten_path_similar_prefix_not_home() {
        if let Some(home) = dirs::home_dir() {
            if let Some(home_str) = home.to_str() {
                let path = format!("{}extra/not/home", home_str);
                let shortened = shorten_path(&path);
                assert_eq!(shortened, format!("~extra/not/home"));
            }
        }
    }

    #[test]
    fn test_shorten_path_preserves_trailing_slash() {
        if let Some(home) = dirs::home_dir() {
            if let Some(home_str) = home.to_str() {
                let path = format!("{}/projects/", home_str);
                let shortened = shorten_path(&path);
                assert_eq!(shortened, "~/projects/");
            }
        }
    }

    // Single source of truth for the preview split. These pin down the row
    // arithmetic that #1521 / #1570 / #1604 each got wrong in a different
    // derivation; now there is only one.
    fn rect(x: u16, y: u16, w: u16, h: u16) -> Rect {
        Rect {
            x,
            y,
            width: w,
            height: h,
        }
    }

    #[test]
    fn layout_hidden_info_gives_output_the_whole_area() {
        // Header toggled off (or compact): no header, no banner, output == area.
        let area = rect(0, 0, 80, 40);
        let l = PreviewLayout::compute(area, false, false, 7);
        assert_eq!(l.info, None);
        assert_eq!(l.banner, None);
        assert_eq!(l.output, area);
        // Compact forces the same regardless of the toggle.
        assert_eq!(PreviewLayout::compute(area, true, true, 7).output, area);
    }

    #[test]
    fn layout_shown_info_carves_header_plus_banner_once() {
        let area = rect(2, 3, 80, 40);
        let l = PreviewLayout::compute(area, false, true, 7);
        // Header: top 7 rows.
        assert_eq!(l.info, Some(rect(2, 3, 80, 7)));
        // Banner: the single row just below the header.
        assert_eq!(l.banner, Some(rect(2, 3 + 7, 80, 1)));
        // Output: the rest, shifted down by header + banner (7 + 1).
        assert_eq!(l.output, rect(2, 3 + 8, 80, 40 - 8));
        // The banner block spans banner + output so its inner == output.
        let block_area = banner_block_area(l.output, l.banner.unwrap());
        assert_eq!(block_area, rect(2, 3 + 7, 80, 40 - 8 + 1));
    }

    #[test]
    fn layout_clamps_when_pane_shorter_than_chrome() {
        // Pane shorter than header + banner: output clamps to zero height and
        // never underflows (the old panic-on-subtraction case).
        let area = rect(0, 0, 80, 3);
        let l = PreviewLayout::compute(area, false, true, 4);
        assert_eq!(l.output.height, 0);
        assert!(l.output.y <= area.y + area.height);
    }

    // End to end: a captured screen exactly as tall as the banner-less output,
    // live-following (offset 0). The scroll must be 0 so the top row (a fresh
    // shell's cursor) stays on screen. This is the #1604 "first row hidden"
    // regression, now expressed against the single layout source.
    #[test]
    fn full_height_capture_does_not_scroll_when_banner_hidden() {
        let area = rect(0, 0, 80, 40);
        let l = PreviewLayout::compute(area, false, false, 7);
        let visible = l.output.height as usize;
        assert_eq!(visible, 40);
        assert_eq!(compute_scroll(visible, visible, 0), 0);
    }

    #[test]
    fn compute_scroll_live_follow_when_content_fits() {
        assert_eq!(compute_scroll(5, 10, 0), 0);
        assert_eq!(compute_scroll(5, 10, 20), 0);
    }

    #[test]
    fn compute_scroll_sticks_to_bottom_with_zero_offset() {
        assert_eq!(compute_scroll(100, 20, 0), 80);
    }

    #[test]
    fn compute_scroll_walks_back_by_offset() {
        assert_eq!(compute_scroll(100, 20, 15), 65);
    }

    #[test]
    fn compute_scroll_saturates_at_top() {
        assert_eq!(compute_scroll(100, 20, 500), 0);
    }

    #[test]
    fn visible_line_range_slices_only_the_viewport() {
        // Content fits: the whole snapshot is the window.
        assert_eq!(visible_line_range(5, 10, 0), (0, 5));
        // Live edge (offset 0): the last `visible_height` lines.
        assert_eq!(visible_line_range(100, 20, 0), (80, 100));
        // Walked back 15: window slides up by 15, still 20 rows tall.
        assert_eq!(visible_line_range(100, 20, 15), (65, 85));
        // Saturated past the top: pinned to the first 20 rows, never negative.
        assert_eq!(visible_line_range(100, 20, 500), (0, 20));
    }

    #[test]
    fn scroll_indicator_hidden_when_live() {
        assert_eq!(format_scroll_indicator(100, 20, 0), None);
    }

    #[test]
    fn scroll_indicator_hidden_when_content_fits() {
        assert_eq!(format_scroll_indicator(10, 20, 5), None);
    }

    #[test]
    fn scroll_indicator_reports_position_and_max() {
        assert_eq!(
            format_scroll_indicator(100, 20, 15),
            Some(" [15/80] ".to_string())
        );
    }

    #[test]
    fn scroll_indicator_clamps_to_max() {
        assert_eq!(
            format_scroll_indicator(100, 20, 500),
            Some(" [80/80] ".to_string())
        );
    }

    // `agent_info_height` drives both the preview layout split in
    // `render_with_cache` and the live-send sync resize in
    // `HomeView::finalize_live_send_resize`. A one-row drift here brings
    // the shifted-preview bug right back, so each branch of the formula
    // gets a dedicated case.
    mod agent_info_height {
        use super::super::agent_info_height;
        use crate::session::{Instance, SandboxInfo, WorktreeInfo};
        use chrono::Utc;

        fn worktree(base_branch: Option<&str>) -> WorktreeInfo {
            WorktreeInfo {
                branch: "feature/x".into(),
                main_repo_path: "/repo".into(),
                managed_by_aoe: true,
                created_at: Utc::now(),
                base_branch: base_branch.map(str::to_string),
            }
        }

        fn enabled_sandbox() -> SandboxInfo {
            SandboxInfo {
                enabled: true,
                container_id: None,
                image: "img".into(),
                container_name: "ctr".into(),
                extra_env: None,
                custom_instruction: None,
                before_start_env: Vec::new(),
                container_workdir: None,
            }
        }

        #[test]
        fn plain_session_is_three_rows() {
            let inst = Instance::new("plain", "/tmp/plain");
            assert_eq!(agent_info_height(&inst), 3);
        }

        #[test]
        fn sandboxed_adds_one_row() {
            let mut inst = Instance::new("sandboxed", "/tmp/sandboxed");
            inst.sandbox_info = Some(enabled_sandbox());
            assert_eq!(agent_info_height(&inst), 4);
        }

        #[test]
        fn worktree_without_base_branch_adds_four_rows() {
            let mut inst = Instance::new("wt", "/tmp/wt");
            inst.worktree_info = Some(worktree(None));
            assert_eq!(agent_info_height(&inst), 3 + 4);
        }

        #[test]
        fn worktree_with_base_branch_adds_five_rows() {
            let mut inst = Instance::new("wt-base", "/tmp/wt-base");
            inst.worktree_info = Some(worktree(Some("main")));
            assert_eq!(agent_info_height(&inst), 3 + 4 + 1);
        }

        #[test]
        fn sandboxed_plus_worktree_with_base_branch_is_max() {
            let mut inst = Instance::new("both", "/tmp/both");
            inst.sandbox_info = Some(enabled_sandbox());
            inst.worktree_info = Some(worktree(Some("main")));
            assert_eq!(agent_info_height(&inst), 3 + 1 + 4 + 1);
        }

        #[test]
        fn disabled_sandbox_does_not_count() {
            let mut inst = Instance::new("disabled", "/tmp/disabled");
            let mut sandbox = enabled_sandbox();
            sandbox.enabled = false;
            inst.sandbox_info = Some(sandbox);
            assert_eq!(agent_info_height(&inst), 3);
        }

        #[test]
        fn ssh_adds_one_row() {
            let mut inst = Instance::new("remote", "~");
            inst.ssh_info = Some(
                crate::session::SshInfo::from_input("ubuntu@gpu-box", None, None, None, false)
                    .unwrap(),
            );
            assert_eq!(agent_info_height(&inst), 4);
        }
    }

    // Terminal-view counterpart of `agent_info_height`. Same drift-guard
    // motivation: the live-send sync resize against a terminal target
    // sizes the tmux pane to `inner - terminal_info_height - 1`. A wrong
    // formula here brings the shifted-preview bug back in Terminal view.
    mod terminal_info_height {
        use super::super::terminal_info_height;
        use crate::session::{Instance, SandboxInfo, WorktreeInfo};
        use chrono::Utc;

        fn enabled_sandbox() -> SandboxInfo {
            SandboxInfo {
                enabled: true,
                container_id: None,
                image: "img".into(),
                container_name: "ctr".into(),
                extra_env: None,
                custom_instruction: None,
                before_start_env: Vec::new(),
                container_workdir: None,
            }
        }

        #[test]
        fn plain_session_is_three_rows() {
            let inst = Instance::new("plain", "/tmp/plain");
            assert_eq!(terminal_info_height(&inst), 3);
        }

        #[test]
        fn sandboxed_adds_one_row() {
            let mut inst = Instance::new("sandboxed", "/tmp/sandboxed");
            inst.sandbox_info = Some(enabled_sandbox());
            assert_eq!(terminal_info_height(&inst), 4);
        }

        #[test]
        fn disabled_sandbox_does_not_count() {
            let mut inst = Instance::new("disabled", "/tmp/disabled");
            let mut sandbox = enabled_sandbox();
            sandbox.enabled = false;
            inst.sandbox_info = Some(sandbox);
            assert_eq!(terminal_info_height(&inst), 3);
        }

        #[test]
        fn worktree_info_does_not_count() {
            // Worktree info is an Agent-view-only block; the terminal
            // view doesn't render it, so the height stays at 3.
            let mut inst = Instance::new("wt", "/tmp/wt");
            inst.worktree_info = Some(WorktreeInfo {
                branch: "feature/x".into(),
                main_repo_path: "/repo".into(),
                managed_by_aoe: true,
                created_at: Utc::now(),
                base_branch: Some("main".into()),
            });
            assert_eq!(terminal_info_height(&inst), 3);
        }

        #[test]
        fn ssh_adds_one_row() {
            let mut inst = Instance::new("remote", "~");
            inst.ssh_info = Some(
                crate::session::SshInfo::from_input("gpu-box", None, None, None, false).unwrap(),
            );
            assert_eq!(terminal_info_height(&inst), 4);
        }
    }

    #[test]
    fn narrow_preview_panes_never_panic_during_slide_animations() {
        use ratatui::backend::TestBackend;
        use ratatui::Terminal;

        let mut inst = Instance::new("slide-test", "/tmp/slide-test");
        let parsed = parse_output_text("line 1\n\x1b[32mgreen line 2\x1b[0m\nline 3\n");
        let theme = crate::tui::styles::load_theme("kanagawa-wave");
        let backend = TestBackend::new(20, 20);
        let mut terminal = Terminal::new(backend).unwrap();

        for w in 0..=4u16 {
            for h in 0..=4u16 {
                let area = Rect::new(0, 0, w, h);
                for show_info in [false, true] {
                    terminal
                        .draw(|f| {
                            Preview::render_with_cache(
                                f,
                                area,
                                &inst,
                                CachedPreview::from_text(Some(&parsed)),
                                0,
                                &theme,
                                Duration::from_secs(60),
                                false,
                                show_info,
                            );
                        })
                        .unwrap();
                    terminal
                        .draw(|f| {
                            Preview::render_terminal_preview(
                                f,
                                area,
                                &inst,
                                true,
                                CachedPreview::from_text(Some(&parsed)),
                                0,
                                &theme,
                                false,
                                show_info,
                            );
                        })
                        .unwrap();
                }
            }
        }

        // Also exercise error rendering and empty output on narrow widths.
        inst.last_error = Some("failed to connect\nsecond line".to_string());
        for w in 0..=4u16 {
            for h in 0..=3u16 {
                let area = Rect::new(0, 0, w, h);
                terminal
                    .draw(|f| {
                        Preview::render_with_cache(
                            f,
                            area,
                            &inst,
                            CachedPreview::from_text(None),
                            0,
                            &theme,
                            Duration::from_secs(60),
                            false,
                            false,
                        );
                    })
                    .unwrap();
            }
        }
    }

    #[test]
    fn parse_output_text_fast_paths_match_ansi_to_tui_and_strip_osc_st() {
        let plain_cases = [
            "",
            "hello",
            "hello\n",
            "line 1\nline 2",
            "line 1\nline 2\n",
            "line 1\n\nline 3\n",
            "\n",
            "col1\tcol2\nwide 你好 🚀\n",
        ];
        for input in plain_cases {
            let parsed = parse_output_text(input);
            let baseline = input.into_text().unwrap();
            assert_eq!(parsed, baseline, "plain fast path diverged for {input:?}");
        }

        // ANSI SGR without OSC ST bypasses strip_osc_st and preserves colors.
        let sgr = "\x1b[32mgreen\x1b[0m plain\n\x1b[1;31mbold red\x1b[0m\n";
        assert_eq!(parse_output_text(sgr), sgr.into_text().unwrap());

        // BEL-terminated OSC without ST passes straight through unchanged.
        let osc_bel = "\x1b]0;window title\x07visible\n";
        assert_eq!(parse_output_text(osc_bel), osc_bel.into_text().unwrap());

        // ST-terminated OSC (e.g. OSC 8 hyperlinks) is stripped before parsing.
        let osc_st = "see \x1b]8;;https://example.com\x1b\\link\x1b]8;;\x1b\\ now\n";
        let parsed = parse_output_text(osc_st);
        let rendered: String = parsed
            .lines
            .iter()
            .flat_map(|l| l.spans.iter().map(|s| s.content.as_ref()))
            .collect();
        assert_eq!(rendered, "see link now");
    }

    #[test]
    fn render_scrolled_output_matches_paragraph_and_clips_oversized_visible_height() {
        use ratatui::backend::TestBackend;
        use ratatui::Terminal;

        let text = Text::from(vec![
            Line::from(vec![
                Span::styled("row0 ", Style::default().fg(Color::Red)),
                Span::raw("truncated beyond width"),
            ]),
            Line::from(Span::styled("centered", Style::default().fg(Color::Green)))
                .alignment(Alignment::Center),
            Line::from("wide 你好世界 end").style(Style::default().bg(Color::DarkGray)),
            Line::from("tail").alignment(Alignment::Right),
        ]);
        let base_style = Style::default().fg(Color::White);
        let area = Rect::new(1, 1, 14, 3);

        let mut direct_term = Terminal::new(TestBackend::new(16, 5)).unwrap();
        direct_term
            .draw(|f| {
                render_scrolled_output(f, area, &text, text.lines.len(), 3, 1, base_style);
            })
            .unwrap();

        let mut para_term = Terminal::new(TestBackend::new(16, 5)).unwrap();
        para_term
            .draw(|f| {
                let slice = Text::from(text.lines[0..3].to_vec());
                f.render_widget(Paragraph::new(slice).style(base_style), area);
            })
            .unwrap();

        assert_eq!(
            direct_term.backend().buffer(),
            para_term.backend().buffer(),
            "direct line rendering must match Paragraph cell-for-cell"
        );

        // Even if a caller passes visible_height > area.height, rendering clips
        // safely to area.height without panicking.
        direct_term
            .draw(|f| {
                render_scrolled_output(
                    f,
                    Rect::new(0, 0, 10, 2),
                    &text,
                    text.lines.len(),
                    10,
                    0,
                    base_style,
                );
            })
            .unwrap();
    }

    #[test]
    fn shorten_path_cache_is_consistent_across_repeated_calls() {
        if let Some(home) = dirs::home_dir() {
            if let Some(home_str) = home.to_str() {
                let p = format!("{home_str}/cached_proj/subdir");
                let first = shorten_path(&p);
                let second = shorten_path(&p);
                assert_eq!(first, "~/cached_proj/subdir");
                assert_eq!(first, second);
            }
        }
    }

    #[test]
    fn render_info_shows_ssh_host_and_raw_remote_path_without_local_shortening() {
        use ratatui::backend::TestBackend;
        use ratatui::Terminal;

        // Even if the remote path happens to start with the local user's home
        // directory, SSH preview must display it verbatim rather than running
        // local `shorten_path`.
        let remote_path = dirs::home_dir()
            .and_then(|h| h.to_str().map(|s| format!("{s}/remote-repo")))
            .unwrap_or_else(|| "/srv/remote-repo".to_string());
        let mut inst = Instance::new("remote-dev", &remote_path);
        inst.ssh_info = Some(
            crate::session::SshInfo::from_input("ubuntu@gpu-box:2222", None, None, None, true)
                .unwrap(),
        );
        let theme = crate::tui::styles::load_theme("kanagawa-wave");
        let mut terminal = Terminal::new(TestBackend::new(90, 8)).unwrap();
        terminal
            .draw(|f| {
                Preview::render_info(f, f.area(), &inst, &theme, Duration::from_secs(60));
            })
            .unwrap();

        let buf = terminal.backend().buffer();
        let text: String = (0..buf.area.height)
            .map(|r| {
                (0..buf.area.width)
                    .map(|c| buf[(c, r)].symbol())
                    .collect::<String>()
            })
            .collect::<Vec<_>>()
            .join("\n");

        assert!(
            text.contains("Host:") && text.contains("ubuntu@gpu-box:2222"),
            "SSH preview info must display Host:<display_host>, got:\n{text}"
        );
        assert!(
            text.contains(&remote_path),
            "SSH preview info must display raw remote path '{remote_path}' without local shorten_path, got:\n{text}"
        );
    }

    #[test]
    fn snapshot_pill_split_reserves_bottom_row_without_underflow() {
        let (body, pill) = snapshot_pill_split(Rect::new(4, 2, 80, 20));
        assert_eq!(body, Rect::new(4, 2, 80, 19));
        assert_eq!(pill, Some(Rect::new(4, 21, 80, 1)));

        let (tiny_body, tiny_pill) = snapshot_pill_split(Rect::new(0, 0, 40, 1));
        assert_eq!(tiny_body.height, 0);
        assert_eq!(tiny_pill, Some(Rect::new(0, 0, 40, 1)));

        let (empty_body, empty_pill) = snapshot_pill_split(Rect::new(0, 0, 0, 0));
        assert_eq!(empty_body.width, 0);
        assert_eq!(empty_pill, None);
    }

    #[test]
    fn render_snapshot_preview_paints_last_screen_and_resume_pill() {
        use ratatui::backend::TestBackend;
        use ratatui::Terminal;

        let mut inst = Instance::new("resume-demo", "/tmp/demo");
        inst.status = crate::session::Status::Stopped;
        let snapshot = parse_output_text(
            "\x1b[32mAssistant:\x1b[0m Finished refactoring auth.\nReady for next step.\n",
        );
        let theme = crate::tui::styles::load_theme("kanagawa-wave");
        let mut terminal = Terminal::new(TestBackend::new(90, 12)).unwrap();
        terminal
            .draw(|f| {
                render_snapshot_preview(
                    f,
                    f.area(),
                    &inst,
                    CachedPreview::from_text(Some(&snapshot)),
                    0,
                    STOPPED_SNAPSHOT_BADGE,
                    &theme,
                    Duration::from_secs(60),
                    false,
                    false,
                );
            })
            .unwrap();

        let buf = terminal.backend().buffer();
        let text: String = (0..buf.area.height)
            .map(|r| {
                (0..buf.area.width)
                    .map(|c| buf[(c, r)].symbol())
                    .collect::<String>()
            })
            .collect::<Vec<_>>()
            .join("\n");

        assert!(
            text.contains("Finished refactoring auth."),
            "snapshot preview must render saved conversation text, got:\n{text}"
        );
        assert!(
            text.contains("Last screen · Enter to resume conversation"),
            "snapshot preview must render resume pill on bottom row, got:\n{text}"
        );
    }
}
