//! Rendering for HomeView

use chrono::{DateTime, Utc};
use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use ratatui::prelude::*;
use ratatui::widgets::*;
use std::borrow::Cow;
use std::time::{Duration, Instant};

use rattles::presets::prelude as spinners;

use super::{
    get_indent, live_send, HomeView, TerminalMode, ViewMode, ICON_ARCHIVED_SECTION, ICON_COLLAPSED,
    ICON_DELETING, ICON_DORMANT, ICON_ERROR, ICON_EXPANDED, ICON_IDLE, ICON_INACTIVE_SECTION,
    ICON_PINNED, ICON_STOPPED, ICON_TRASH_SECTION, ICON_UNKNOWN, ICON_UNREAD,
};
use crate::containers::image_update::ImageUpdate;
use crate::session::config::{GroupByMode, RowTagMode, SortOrder};
use crate::session::{Item, Status};
use crate::tui::components::preview::{self, CachedPreview};
use crate::tui::components::{
    format_scroll_indicator, set_prefixed_input_cursor_position, truncate_to_width, HelpOverlay,
    Preview,
};
use crate::tui::responsive;
use crate::tui::styles::{has_min_contrast, Theme};
use crate::update::UpdateInfo;

/// Derive a frame offset from a session's creation timestamp so that
/// sessions started at different times show visually distinct spinner positions.
fn session_offset(created_at: &DateTime<Utc>) -> usize {
    created_at.timestamp_millis() as usize
}

/// Build the list-pane title.
///
/// `prefix` is the leading label ("aoe", "Terminals", "Tool: <name>").
/// `profile` is `Some(name)` only when a real filter is active; when `None`,
/// the `[<profile>]` segment is omitted so the default all-profiles state
/// stays uncluttered.
/// Group and sort state hang off the prefix as `· project` / `· <sort label>`
/// segments, each dropped when it matches the default.
fn compose_list_title(
    prefix: &str,
    profile: Option<&str>,
    group_by: GroupByMode,
    sort_order: SortOrder,
) -> String {
    let mut suffix = String::new();
    match group_by {
        GroupByMode::Project => suffix.push_str(" · project"),
        GroupByMode::Org => suffix.push_str(" · org"),
        GroupByMode::Manual => {}
    }
    if sort_order != SortOrder::default() {
        suffix.push_str(" · ");
        suffix.push_str(sort_order.label());
    }
    let profile_tag = match profile {
        Some(name) => format!(" [{}]", name),
        None => String::new(),
    };
    format!(" {}{}{} ", prefix, profile_tag, suffix)
}

/// Source of truth for the pane-arrangement passed to `render_list` /
/// `render_preview`, so their border masks honor DESIGN.md's single-shared-
/// separator invariant.
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
enum PaneLayout {
    Collapsed,
    Stacked,
    SideBySide,
}

impl PaneLayout {
    /// Border mask for the list block. SideBySide draws full rounded borders
    /// (`Borders::ALL`) so the left sidebar and right preview float as two
    /// distinct Kanagawa cards separated by a 1-column dark gutter. Stacked
    /// drops BOTTOM so the preview's TOP stays a clean horizontal seam.
    fn list_borders(self) -> Borders {
        match self {
            PaneLayout::Stacked | PaneLayout::Collapsed => {
                Borders::TOP | Borders::LEFT | Borders::RIGHT
            }
            PaneLayout::SideBySide => Borders::ALL,
        }
    }

    /// Border mask for the preview block.
    fn preview_borders(self) -> Borders {
        match self {
            PaneLayout::Collapsed | PaneLayout::Stacked | PaneLayout::SideBySide => Borders::ALL,
        }
    }
}

/// Pre-allocated ASCII space run so per-frame card/row padding avoids heap
/// allocations on every line rendered at 60fps.
const SPACES: &str = "                                                                                                                                ";
/// Pre-allocated dotted hairline (`┄`, U+2504, 3 bytes each × 128) for group
/// headers.
const HAIRLINES: &str = "┄┄┄┄┄┄┄┄┄┄┄┄┄┄┄┄┄┄┄┄┄┄┄┄┄┄┄┄┄┄┄┄┄┄┄┄┄┄┄┄┄┄┄┄┄┄┄┄┄┄┄┄┄┄┄┄┄┄┄┄┄┄┄┄┄┄┄┄┄┄┄┄┄┄┄┄┄┄┄┄┄┄┄┄┄┄┄┄┄┄┄┄┄┄┄┄┄┄┄┄┄┄┄┄┄┄┄┄┄┄┄┄┄┄┄┄┄┄┄┄┄┄┄┄┄┄┄┄";
/// Pre-allocated solid shelf divider (`─`, U+2500, 3 bytes each × 128).
const DIVIDERS: &str = "────────────────────────────────────────────────────────────────────────────────────────────────────────────────────────────────";

#[inline]
fn spaces_cow(n: usize) -> Cow<'static, str> {
    if n <= SPACES.len() {
        Cow::Borrowed(&SPACES[..n])
    } else {
        Cow::Owned(" ".repeat(n))
    }
}

#[inline]
fn hairline_cow(n: usize) -> Cow<'static, str> {
    const UNIT: usize = "┄".len();
    let max_chars = HAIRLINES.len() / UNIT;
    if n <= max_chars {
        Cow::Borrowed(&HAIRLINES[..n * UNIT])
    } else {
        Cow::Owned("┄".repeat(n))
    }
}

#[inline]
fn divider_cow(n: usize) -> Cow<'static, str> {
    const UNIT: usize = "─".len();
    let max_chars = DIVIDERS.len() / UNIT;
    if n <= max_chars {
        Cow::Borrowed(&DIVIDERS[..n * UNIT])
    } else {
        Cow::Owned("─".repeat(n))
    }
}

/// Rows occupied by a single sidebar workspace item: sessions render as 2-line
/// cards (title + flush-right status on row 1, muted branch + age on row 2),
/// while group headers stay 1 crisp line.
pub(super) fn sidebar_item_height(item: &Item) -> usize {
    match item {
        Item::Session { .. } => 2,
        Item::Group { .. } => 1,
    }
}

/// Compute the visible slice `(start, end, has_more_above, has_more_below)` for
/// a variable-height sidebar list anchored at `start`, pulling `start` up only
/// if the bottom of the list (`end == n`) leaves unused vertical space.
pub(super) fn fit_card_window_from(
    items: &[Item],
    mut start: usize,
    visible_height: usize,
) -> (usize, usize, bool, bool) {
    let n = items.len();
    if n == 0 || visible_height == 0 {
        return (0, 0, false, false);
    }

    let total_rows: usize = items.iter().map(sidebar_item_height).sum();
    if total_rows <= visible_height {
        return (0, n, false, false);
    }

    start = start.min(n - 1);
    let first_h = sidebar_item_height(&items[start]);
    if visible_height <= first_h {
        return (start, start + 1, false, false);
    }

    let mut has_above = start > 0;
    let above_rows = usize::from(has_above);
    let mut end = start;
    let mut rows = 0usize;
    while end < n {
        let h = sidebar_item_height(&items[end]);
        let reserved_below = usize::from(end + 1 < n);
        if above_rows + rows + h + reserved_below <= visible_height {
            rows += h;
            end += 1;
        } else {
            break;
        }
    }
    if end == start {
        if above_rows + first_h <= visible_height {
            rows = first_h;
            end = start + 1;
        } else {
            return (start, start + 1, false, false);
        }
    }

    // If we reached the bottom (`end == n`) with leftover space (e.g. after a
    // deletion or terminal resize), pull `start` upward so the bottom of the
    // sidebar never sits half-empty while items hide above.
    if end == n && start > 0 {
        while start > 0 {
            let h = sidebar_item_height(&items[start - 1]);
            let next_above = usize::from(start - 1 > 0);
            if rows + h + next_above <= visible_height {
                start -= 1;
                rows += h;
            } else {
                break;
            }
        }
        has_above = start > 0;
    }

    let has_more_above = has_above && rows < visible_height;
    let has_more_below = end < n && rows + usize::from(has_more_above) < visible_height;
    (start, end, has_more_above, has_more_below)
}

/// Compute the visible slice `(start, end, has_more_above, has_more_below)` for
/// a variable-height sidebar list using a sticky `prev_scroll_start`:
/// - If `cursor` (including both rows of a 2-line session card) is ALREADY
///   visible in the window starting at `prev_scroll_start`, keep the viewport
///   anchored right where it is so clicking any visible card NEVER shifts the
///   list out from under the mouse pointer.
/// - If `cursor` moves above the viewport, scroll up minimally so `cursor`
///   becomes the top visible item.
/// - If `cursor` moves below the viewport, scroll down minimally so `cursor`
///   lands cleanly at the bottom of the viewport.
pub(super) fn compute_card_scroll(
    items: &[Item],
    cursor: usize,
    prev_scroll_start: usize,
    visible_height: usize,
) -> (usize, usize, bool, bool) {
    let n = items.len();
    if n == 0 || visible_height == 0 {
        return (0, 0, false, false);
    }
    let cursor = cursor.min(n - 1);

    let total_rows: usize = items.iter().map(sidebar_item_height).sum();
    if total_rows <= visible_height {
        return (0, n, false, false);
    }

    // On tiny viewports that can barely hold the selected card, drop indicators
    // so the cursor item itself is never hidden behind `[N more above/below]`.
    let cursor_h = sidebar_item_height(&items[cursor]);
    if visible_height <= cursor_h {
        return (cursor, cursor + 1, false, false);
    }

    let prev_start = prev_scroll_start.min(n - 1);

    if cursor >= prev_start {
        let (start, end, above, below) = fit_card_window_from(items, prev_start, visible_height);
        if cursor >= start && cursor < end {
            return (start, end, above, below);
        }
    }

    if cursor < prev_start {
        return fit_card_window_from(items, cursor, visible_height);
    }

    // Cursor moved below the viewport: anchor the window on `cursor` and pull
    // `start` upward to fill the available height while reserving indicator rows.
    let mut start = cursor;
    let mut end = cursor + 1;
    let mut rows = cursor_h;
    let below_fixed = usize::from(end < n);

    while start > 0 {
        let h = sidebar_item_height(&items[start - 1]);
        let next_above = usize::from(start - 1 > 0);
        if rows + h + next_above + below_fixed <= visible_height {
            start -= 1;
            rows += h;
        } else {
            break;
        }
    }

    // Fill any leftover rows below `cursor` (e.g. a 1-line group header).
    while end < n {
        let h = sidebar_item_height(&items[end]);
        let above = usize::from(start > 0);
        let next_below = usize::from(end + 1 < n);
        if rows + h + above + next_below <= visible_height {
            rows += h;
            end += 1;
        } else {
            break;
        }
    }

    // Only show indicators that actually fit alongside the selected card.
    let has_more_above = start > 0 && rows < visible_height;
    let has_more_below = end < n && rows + usize::from(has_more_above) < visible_height;

    (start, end, has_more_above, has_more_below)
}

/// Fit a 1-line-per-item pinned shelf window anchored at `start`.
pub(super) fn fit_shelf_window_from(
    total: usize,
    start: usize,
    visible_height: usize,
) -> crate::tui::components::scroll::ScrollLayout {
    use crate::tui::components::scroll::ScrollLayout;
    if total == 0 || visible_height == 0 {
        return ScrollLayout {
            scroll_offset: 0,
            list_visible: 0,
            has_more_above: false,
            has_more_below: false,
        };
    }
    if total <= visible_height {
        return ScrollLayout {
            scroll_offset: 0,
            list_visible: total,
            has_more_above: false,
            has_more_below: false,
        };
    }
    if visible_height <= 1 {
        return ScrollLayout {
            scroll_offset: start.min(total - 1),
            list_visible: 1,
            has_more_above: false,
            has_more_below: false,
        };
    }
    let max_start = total.saturating_sub(visible_height.saturating_sub(1));
    let scroll_offset = start.min(max_start);
    let has_more_above = scroll_offset > 0;
    let items_from_offset = total.saturating_sub(scroll_offset);
    let available = if has_more_above {
        visible_height - 1
    } else {
        visible_height
    };
    let (mut list_visible, mut has_more_above, mut has_more_below) =
        if items_from_offset > available {
            (available.saturating_sub(1), has_more_above, true)
        } else {
            (items_from_offset.min(available), has_more_above, false)
        };
    if list_visible == 0 {
        if has_more_below {
            has_more_below = false;
            list_visible = 1;
        }
        if list_visible == 0 && has_more_above {
            has_more_above = false;
            list_visible = 1;
        }
    }
    ScrollLayout {
        scroll_offset,
        list_visible,
        has_more_above,
        has_more_below,
    }
}

/// Sticky 1-line-per-item scroll for the pinned bottom shelf: keeps
/// `prev_scroll` anchored whenever `cursor` is already inside the visible
/// shelf window.
pub(super) fn compute_sticky_shelf_scroll(
    total: usize,
    cursor: usize,
    prev_scroll: usize,
    visible_height: usize,
) -> crate::tui::components::scroll::ScrollLayout {
    if total == 0 || visible_height == 0 || total <= visible_height {
        return fit_shelf_window_from(total, 0, visible_height);
    }
    let cursor = cursor.min(total - 1);
    if visible_height <= 1 {
        return fit_shelf_window_from(total, cursor, visible_height);
    }
    let current = fit_shelf_window_from(total, prev_scroll, visible_height);
    if cursor >= current.scroll_offset && cursor < current.scroll_offset + current.list_visible {
        return current;
    }
    if cursor < current.scroll_offset {
        return fit_shelf_window_from(total, cursor, visible_height);
    }
    crate::tui::components::scroll::calculate_scroll(total, cursor, visible_height)
}

/// Extra rows captured beyond the visible window so moderate scrolls don't
/// force a fresh capture on every wheel tick. Cache invalidation uses the same
/// reserve to decide when the captured window can no longer cover the
/// requested scroll.
const CAPTURE_BUFFER: u16 = 20;

/// Rows the compact system-health strip occupies.
const DIAGNOSTICS_STRIP_HEIGHT: u16 = 1;

/// Window captured while the user is off the live edge (reading scrollback):
/// the full scrollback in one shot, rather than a window that tracks the offset
/// and re-anchors to the advancing live edge on every capture. Matches tmux's
/// default `history-limit` and the VT grid's `SCROLLBACK_LINES`, so the frozen
/// snapshot spans the whole history a live pane could have accumulated.
const READING_CAPTURE_LINES: u16 = 2000;

/// Map a tmux pane cursor onto the preview's output rect for live-send.
///
/// `output` is the rect the captured pane text paints into; `visible_rows` is
/// its height in rows; `line_count` is the parsed capture's line count (the
/// same value the renderer feeds to `compute_scroll`); `cursor` carries the
/// pane's `(x, y)` (counted from the top of the visible screen) plus
/// `pane_height`. The renderer bottom-anchors the capture ONLY when it
/// overflows `output`; a capture shorter than `output` paints from the top
/// (`compute_scroll` returns 0). Anchor the cursor the same way so it tracks
/// the text: a screen row maps to `output.y + (min(line_count, visible_rows) -
/// pane_height) + cursor.y`. With the pane sized to the output area and a
/// full-height capture the delta is zero and this is just `output.y +
/// cursor.y`. When the pane is a row or more shorter than `output` and the
/// capture doesn't overflow (an alt-screen prompt, or the frame after a
/// resize), using the bare `visible_rows` here would paint the cursor a row
/// BELOW the text the user typed (#2742); clamping to `line_count` keeps them
/// aligned. A hidden cursor, or one that maps outside `output`, yields `None`.
fn map_live_preview_cursor(
    output: Rect,
    visible_rows: usize,
    line_count: usize,
    cursor: crate::tmux::PaneCursor,
) -> Option<Position> {
    if !cursor.visible {
        return None;
    }
    let anchor = line_count.min(visible_rows) as i32;
    let row = output.y as i32 + (anchor - cursor.pane_height as i32) + cursor.y as i32;
    let col = output.x as i32 + cursor.x as i32;
    if row < output.y as i32
        || row >= output.y as i32 + output.height as i32
        || col < output.x as i32
        || col >= output.x as i32 + output.width as i32
    {
        return None;
    }
    Some(Position::new(col as u16, row as u16))
}

/// Whether the live-send hardware cursor belongs on the preview this frame.
/// A text selection owns the highlighted cells, so the independently blinking
/// terminal cursor stays hidden until the selection is dismissed.
fn live_preview_cursor_enabled(
    live_send_active: bool,
    scroll_offset: u16,
    has_selection: bool,
) -> bool {
    live_send_active && scroll_offset == 0 && !has_selection
}

/// Apply a stable selection overlay while retaining harmless text emphasis.
/// Reverse, blink, and hidden modifiers can override the selection colors or
/// make individual highlighted cells flash, so the overlay suppresses them.
fn apply_preview_selection_style(cell: &mut ratatui::buffer::Cell, fg: Color, bg: Color) {
    cell.set_bg(bg).set_fg(fg);
    cell.modifier.remove(
        Modifier::REVERSED | Modifier::SLOW_BLINK | Modifier::RAPID_BLINK | Modifier::HIDDEN,
    );
}

/// Subtle tinted background for `[gato chat ...]` envelope pills in live
/// terminal previews. Uses a 16% blend from `background` toward `accent` on
/// RGB themes so it stays legible on both dark and light palettes, falling
/// back to `session_selection` on 16/256-color palettes.
fn chat_header_tint_bg(theme: &Theme) -> Color {
    match (theme.background, theme.accent) {
        (Color::Rgb(..), Color::Rgb(..)) => lerp_rgb(theme.background, theme.accent, 0.16),
        _ => theme.session_selection,
    }
}

/// Fast zero-allocation pre-check testing whether row `y` within `area`
/// contains the ASCII bytes `"gato chat"`. Since `'g'` only appears at byte 0
/// of the needle, a single match index handles overlaps without a prefix table.
fn row_contains_gato_chat(buf: &Buffer, area: Rect, y: u16) -> bool {
    const NEEDLE: &[u8] = b"gato chat";
    let mut matched = 0usize;
    let x_end = area.right();
    for x in area.x..x_end {
        let cell = &buf[(x, y)];
        if matches!(cell.diff_option, ratatui::buffer::CellDiffOption::Skip) {
            continue;
        }
        for &b in cell.symbol().as_bytes() {
            if b == NEEDLE[matched] {
                matched += 1;
                if matched == NEEDLE.len() {
                    return true;
                }
            } else if b == NEEDLE[0] {
                matched = 1;
            } else {
                matched = 0;
            }
        }
    }
    false
}

/// Apply foreground, optional background, and modifiers to the lead buffer
/// cells covering `[byte_start, byte_end)` in the reconstructed row text.
/// Continuation cells of multi-width Unicode glyphs are never touched so wide
/// characters are never corrupted.
#[allow(clippy::too_many_arguments)]
fn style_row_byte_range(
    buf: &mut Buffer,
    y: u16,
    cell_spans: &[(usize, usize, u16)],
    byte_start: usize,
    byte_end: usize,
    fg: Color,
    bg: Option<Color>,
    add_mod: Modifier,
) {
    if byte_start >= byte_end {
        return;
    }
    for &(bs, be, col_x) in cell_spans {
        if be <= byte_start {
            continue;
        }
        if bs >= byte_end {
            break;
        }
        let cell = &mut buf[(col_x, y)];
        cell.set_fg(fg);
        if let Some(bg_col) = bg {
            cell.set_bg(bg_col);
        }
        cell.modifier.remove(
            Modifier::DIM
                | Modifier::REVERSED
                | Modifier::HIDDEN
                | Modifier::SLOW_BLINK
                | Modifier::RAPID_BLINK,
        );
        cell.modifier.insert(add_mod);
    }
}

/// Find the byte span `(start, end)` of the quoted peer title following
/// `from "` or `talk to "` inside a `[gato chat ...]` header.
fn find_quoted_peer_span(header: &str) -> Option<(usize, usize)> {
    let quote_start = header
        .find("from \"")
        .map(|i| i + "from ".len())
        .or_else(|| header.find("talk to \"").map(|i| i + "talk to ".len()))?;
    let rest = &header[quote_start + 1..];
    let bytes = rest.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'\\' && i + 1 < bytes.len() {
            i += 2;
            continue;
        }
        if bytes[i] == b'"' {
            return Some((quote_start, quote_start + 1 + i + 1));
        }
        i += 1;
    }
    let end = header.trim_end().len();
    (end > quote_start).then_some((quote_start, end))
}

/// Find the closing `]` of a `[gato chat ...]` envelope header while respecting
/// double-quoted peer titles. Returns the exclusive byte offset after `]`, or
/// the trimmed line end if the header wrapped across rows.
fn find_bracket_header_end(slice: &str) -> usize {
    let bytes = slice.as_bytes();
    let mut in_quotes = false;
    let mut i = 1; // skip leading '['
    while i < bytes.len() {
        match bytes[i] {
            b'\\' if in_quotes && i + 1 < bytes.len() => {
                i += 2;
                continue;
            }
            b'"' => in_quotes = !in_quotes,
            b']' if !in_quotes => return i + 1,
            _ => {}
        }
        i += 1;
    }
    slice.trim_end().len()
}

/// Highlight `[gato chat #N ...]` / `[gato chat task ...]` envelope headers
/// and `(Reply by running: gato chat reply ...)` / `(Reply with: gato chat reply ...)`
/// command spans directly on rendered preview buffer cells.
///
/// Purely inspects rendered `Buffer` cells (zero disk/fs/tmux I/O) and works
/// identically for local tmux, remote SSH, and structured previews.
pub(super) fn paint_chat_envelope_highlights(buf: &mut Buffer, content_area: Rect, theme: &Theme) {
    let area = content_area.intersection(buf.area);
    if area.width == 0 || area.height == 0 {
        return;
    }

    let x_end = area.right();
    let y_end = area.bottom();
    let tint_bg = chat_header_tint_bg(theme);
    let seq_color = theme.waiting;
    let peer_color = theme.accent;
    let base_fg = theme.text;
    let title_fg = if has_min_contrast(theme.title, tint_bg, 3.0) {
        theme.title
    } else {
        theme.text
    };
    let tool_fg = theme.secondary_text();

    let mut row_text = String::new();
    // `(byte_start, byte_end, lead_col_x)` for each non-continuation cell.
    let mut cell_spans: Vec<(usize, usize, u16)> = Vec::new();

    for y in area.y..y_end {
        // Fast zero-alloc skip for the 99.9% of rows without chat envelopes.
        if !row_contains_gato_chat(buf, area, y) {
            continue;
        }

        row_text.clear();
        cell_spans.clear();
        let mut x = area.x;
        while x < x_end {
            let cell = &buf[(x, y)];
            if matches!(cell.diff_option, ratatui::buffer::CellDiffOption::Skip) {
                x += 1;
                continue;
            }
            let sym = cell.symbol();
            let w = unicode_width::UnicodeWidthStr::width(sym).max(1) as u16;
            let col_w = w.min(x_end - x);
            let bs = row_text.len();
            row_text.push_str(sym);
            let be = row_text.len();
            cell_spans.push((bs, be, x));
            x = x.saturating_add(col_w);
        }

        // 1. Highlight `[gato chat #N ...]` and `[gato chat task ...]` headers.
        let mut search_from = 0usize;
        while let Some(rel) = row_text[search_from..].find("[gato chat ") {
            let header_start = search_from + rel;
            let after_prefix = &row_text[header_start + "[gato chat ".len()..];
            let is_seq_header = after_prefix
                .strip_prefix('#')
                .is_some_and(|rest| rest.as_bytes().first().is_some_and(u8::is_ascii_digit));
            let is_task_header = after_prefix.starts_with("task ")
                || after_prefix.starts_with("task —")
                || after_prefix.starts_with("task -")
                || after_prefix == "task";

            if !is_seq_header && !is_task_header {
                search_from = header_start + "[gato chat ".len();
                continue;
            }

            let header_len = find_bracket_header_end(&row_text[header_start..]);
            let header_end = header_start + header_len;
            let header = &row_text[header_start..header_end];

            // Base pill styling across the whole bracketed header.
            style_row_byte_range(
                buf,
                y,
                &cell_spans,
                header_start,
                header_end,
                base_fg,
                Some(tint_bg),
                Modifier::empty(),
            );

            // Bold `[gato chat` prefix (and `task` keyword on task headers).
            let prefix_len = if is_task_header {
                "[gato chat task".len().min(header.len())
            } else {
                "[gato chat".len().min(header.len())
            };
            style_row_byte_range(
                buf,
                y,
                &cell_spans,
                header_start,
                header_start + prefix_len,
                title_fg,
                Some(tint_bg),
                Modifier::BOLD,
            );

            // Find quoted peer name `"<peer>"` (after `from "` or `talk to "`).
            let peer_span = find_quoted_peer_span(header);
            let seq_limit = peer_span.map_or(header.len(), |(s, _)| s);

            // Highlight `#N` sequence refs (including `reply to #M`) before the
            // peer title in warm gold + bold.
            let h_bytes = header.as_bytes();
            let mut idx = 0usize;
            while idx < seq_limit {
                if h_bytes[idx] == b'#' && idx + 1 < seq_limit && h_bytes[idx + 1].is_ascii_digit()
                {
                    let mut end = idx + 1;
                    while end < seq_limit && h_bytes[end].is_ascii_digit() {
                        end += 1;
                    }
                    style_row_byte_range(
                        buf,
                        y,
                        &cell_spans,
                        header_start + idx,
                        header_start + end,
                        seq_color,
                        Some(tint_bg),
                        Modifier::BOLD,
                    );
                    idx = end;
                } else {
                    idx += 1;
                }
            }

            // Highlight `"<peer>"` in bright accent + bold, and trailing `(<tool>)`.
            if let Some((ps, pe)) = peer_span {
                style_row_byte_range(
                    buf,
                    y,
                    &cell_spans,
                    header_start + ps,
                    header_start + pe,
                    peer_color,
                    Some(tint_bg),
                    Modifier::BOLD,
                );
                if let Some(after_peer) = header.get(pe..) {
                    if let Some(open_paren) = after_peer.find('(') {
                        if let Some(close_paren) = after_peer[open_paren..].find(')') {
                            let ts = header_start + pe + open_paren;
                            let te = ts + close_paren + 1;
                            style_row_byte_range(
                                buf,
                                y,
                                &cell_spans,
                                ts,
                                te,
                                tool_fg,
                                Some(tint_bg),
                                Modifier::empty(),
                            );
                        }
                    }
                }
            }

            // Highlight `expects reply` cue in warm gold + bold if present.
            if let Some(exp_idx) = header.find("expects reply") {
                style_row_byte_range(
                    buf,
                    y,
                    &cell_spans,
                    header_start + exp_idx,
                    header_start + exp_idx + "expects reply".len(),
                    seq_color,
                    Some(tint_bg),
                    Modifier::BOLD,
                );
            }

            search_from = header_end.max(header_start + 1);
        }

        // 2. Highlight `(Reply by running: gato chat reply ...)` and
        // `(Reply with: gato chat reply ...)` command spans.
        for reply_prefix in ["(Reply by running: ", "(Reply with: "] {
            let mut search_from = 0usize;
            while let Some(rel) = row_text[search_from..].find(reply_prefix) {
                let prefix_end = search_from + rel + reply_prefix.len();
                let tail = &row_text[prefix_end..];
                let trimmed = tail.trim_start_matches(' ');
                let ws = tail.len() - trimmed.len();
                let cmd_start = prefix_end + ws;
                if trimmed.starts_with("gato chat reply") {
                    let stop = trimmed
                        .find(" — ")
                        .into_iter()
                        .chain(trimmed.find(')'))
                        .min()
                        .unwrap_or_else(|| trimmed.trim_end().len());
                    let cmd_end = cmd_start + stop;
                    style_row_byte_range(
                        buf,
                        y,
                        &cell_spans,
                        cmd_start,
                        cmd_end,
                        theme.accent,
                        None,
                        Modifier::BOLD,
                    );
                    search_from = cmd_end.max(cmd_start + 1);
                } else {
                    search_from = prefix_end;
                }
            }
        }
    }
}

/// Number of pane lines to capture for the preview, accounting for the user's
/// scrollback offset. A small buffer is added so moderate scrolls don't force a
/// fresh capture on every wheel tick.
fn capture_lines_for(height: u16, scroll_offset: u16) -> usize {
    // Off the live edge (reading scrollback): capture the whole scrollback once
    // so the snapshot stays put. A window that grew by the scroll step each
    // notch was re-anchored to the advancing live edge on every capture, so on a
    // live pane the text under the reader was yanked toward the tail as output
    // streamed. `scroll_exceeds_cache` still fires the single grow when reading
    // begins; after that this wide window keeps covering the offset, so the
    // cache is captured once and then held (the render path stops refreshing it
    // while `preview_is_frozen`).
    //
    // Depth is at least `READING_CAPTURE_LINES` so a normal read is one capture,
    // but grows with the offset past that: a pane whose tmux `history-limit`
    // exceeds the baseline must still be readable to its top, not clamped at
    // 2000 lines.
    if scroll_offset > 0 {
        let depth = (scroll_offset as usize).max(READING_CAPTURE_LINES as usize);
        return (height as usize)
            .saturating_add(depth)
            .saturating_add(CAPTURE_BUFFER as usize);
    }
    (height as usize).saturating_add(CAPTURE_BUFFER as usize)
}

/// Whether the preview holds its captured snapshot instead of following live
/// output. True when the user is reading scrollback (scrolled off the live
/// edge, `scroll_offset > 0`) or has a text selection in flight (an active drag
/// or a finalized highlight, `has_selection`). In both cases applying the
/// worker's bottom-anchored live frames would shift the content out from under
/// the user: the read position gets yanked toward the tail as output streams,
/// or the drag anchors slide off their text. Frozen, wheel-scroll stays smooth
/// and a drag-select tracks exactly the cells under the pointer.
fn preview_frozen(scroll_offset: u16, has_selection: bool) -> bool {
    scroll_offset > 0 || has_selection
}

/// Minimum interval between idle synchronous fallback `capture-pane` forks.
const PREVIEW_REFRESH_MS: u128 = 250;

/// Ceiling on how long a pulsing `capture-pane` worker may be the sole source
/// of truth before the synchronous fallback self-heals (#3559, #3612). A live
/// VT worker handles its own quiet-time resync off the render thread and is
/// trusted for as long as it pulses.
const WORKER_TRUST_CEILING_MS: u128 = 10_000;

/// How long `LiveCaptureWorker::cycles` may stay unchanged before the render
/// thread treats the worker as wedged and falls back to synchronous capture.
const WORKER_PULSE_TIMEOUT: Duration = Duration::from_millis(1_500);

/// Fold an observed capture-worker cycle counter into a liveness verdict and
/// updated observation (#3559).
fn worker_pulse_step(
    cycles: u64,
    prev: Option<(u64, Instant)>,
    now: Instant,
) -> (bool, Option<(u64, Instant)>) {
    match prev {
        None => (false, Some((cycles, now))),
        Some((last, _)) if cycles != last => (true, Some((cycles, now))),
        Some((last, at)) => (
            now.saturating_duration_since(at) < WORKER_PULSE_TIMEOUT,
            Some((last, at)),
        ),
    }
}

/// Whether the synchronous idle fallback poll in `refresh_preview_cache_core`
/// should fire (#3559, #3612).
///
/// A pulsing VT worker suppresses the render-thread `capture-pane` fork
/// completely: firing it every 250ms both stalled typing frames and bypassed
/// the VT channel's DEC 2026 synchronized-update gate, causing flicker when
/// full-screen or inline TUIs (like Antigravity) repainted mid-frame.
fn idle_poll_due(
    frozen: bool,
    idle_elapsed_ms: u128,
    worker_covers_idle: bool,
    worker_is_vt: bool,
) -> bool {
    if frozen || idle_elapsed_ms <= PREVIEW_REFRESH_MS {
        return false;
    }
    if !worker_covers_idle {
        return true;
    }
    !worker_is_vt && idle_elapsed_ms > WORKER_TRUST_CEILING_MS
}

/// Decide whether the cached capture window still covers the requested scroll.
/// Returns true when the cache must be re-captured because the visible window
/// (plus BUFFER headroom) would run past the end of the captured content.
fn scroll_exceeds_cache(cache_captured_lines: usize, height: u16, scroll_offset: u16) -> bool {
    let needed = (height as usize)
        .saturating_add(scroll_offset as usize)
        .saturating_add(CAPTURE_BUFFER as usize);
    needed > cache_captured_lines
}

/// Whether a capture handed back every line the pane holds, so re-capturing
/// could not grow it. `capture_lines_for` asks for `height + CAPTURE_BUFFER`
/// (plus the reading depth when scrolled); a result shorter than that has hit
/// the end of the pane's content and can never satisfy the BUFFER headroom.
///
/// This is the live-view counterpart of the frozen top-of-history fix
/// (`capture_window_stale`): an alternate-screen agent (Claude Code, and any
/// full-screen TUI) keeps no scrollback, so `tmux capture-pane` returns exactly
/// the visible `height` and is always "short" of the headroom. Without this
/// guard `scroll_exceeds_cache` stayed true on every frame, which both re-forked
/// `capture-pane` on the render thread each tick and made `apply_worker_capture`
/// reject every off-thread frame, so the whole capture worker was bypassed for
/// full-screen agents (#1824's offload never applied to them).
///
/// A zero-line result is the cold-cache case (nothing captured yet), not an
/// exhausted pane, so it is deliberately not treated as exhausted.
fn capture_is_exhausted(cache_captured_lines: usize, requested_lines: usize) -> bool {
    cache_captured_lines > 0 && cache_captured_lines < requested_lines
}

/// Whether the cache must be re-captured this frame.
///
/// Live-follow (`!frozen`) keeps `scroll_exceeds_cache`'s `CAPTURE_BUFFER`
/// headroom so a few notches of scroll pre-fetch instead of re-capturing each
/// tick. While frozen we already hold a full-scrollback snapshot, so the
/// headroom is dropped and the test is exact: only a viewport that genuinely
/// runs past the captured content (`visible_rows + offset`) forces a refresh.
/// Keeping the headroom while frozen re-forks `capture-pane` every frame at the
/// physical top of history, where the offset is clamped to
/// `captured_lines - visible_rows` and the extra buffer lines can never exist.
/// `visible_rows` (the rendered body height) is what the offset is clamped
/// against, so it, not the raw pane `height`, is the correct coverage bound.
///
/// Live-follow applies the same "the pane has no more lines" escape via
/// [`capture_is_exhausted`]: an alternate-screen agent's capture is always
/// exactly `height` (no scrollback), so the BUFFER headroom can never be met and
/// demanding it re-forked every frame. A capture shorter than what we asked for
/// is treated as covered, so only a genuinely undersized-but-growable window (in
/// practice a cold cache) forces the refresh.
fn capture_window_stale(
    frozen: bool,
    cache_captured_lines: usize,
    height: u16,
    visible_rows: usize,
    scroll_offset: u16,
) -> bool {
    if frozen {
        visible_rows.saturating_add(scroll_offset as usize) > cache_captured_lines
    } else {
        scroll_exceeds_cache(cache_captured_lines, height, scroll_offset)
            && !capture_is_exhausted(
                cache_captured_lines,
                capture_lines_for(height, scroll_offset),
            )
    }
}

/// What the passive (non-live) preview sync should do this refresh for the
/// wanted `(session_id, cols, rows)` geometry.
#[derive(Debug, PartialEq, Eq)]
pub(super) enum PassiveResizeStep {
    /// The pane already matches; nothing to do (and any armed pending
    /// geometry was transient noise, so the caller drops it).
    InSync,
    /// First sighting of this geometry; remember it and wait one refresh
    /// before resizing.
    Arm,
    /// Same geometry wanted on two consecutive refreshes; resize now.
    Fire,
}

/// Debounce for the passive preview sync: resize only once the same geometry
/// has been wanted on two consecutive refreshes.
///
/// The `EnterLiveSend` / `SendMessage` handlers each draw exactly one frame
/// with a transient "Reviving session..." toast before doing the slow work.
/// That toast claims a one-row bottom bar, so the frame's preview output rect
/// is one row shorter than both the frame before and the frame after. Chasing
/// it resized the agent's detached pane down and straight back up (43 -> 42 ->
/// 43 rows ~30ms apart in the repro), and the double SIGWINCH made
/// bottom-anchored agent UIs visibly jump, worst right as live mode opened.
/// Requiring two consecutive sightings means one-frame transients never reach
/// tmux, while real geometry changes (terminal resize, info-header toggle,
/// persistent update banner) land one refresh later, within the normal poll
/// cadence.
fn passive_resize_step(
    want: &(String, u16, u16),
    synced: Option<&(String, u16, u16)>,
    pending: Option<&(String, u16, u16)>,
) -> PassiveResizeStep {
    if synced == Some(want) {
        PassiveResizeStep::InSync
    } else if pending == Some(want) {
        PassiveResizeStep::Fire
    } else {
        PassiveResizeStep::Arm
    }
}

/// Clamp the user's preview scroll offset to what the freshly captured pane
/// can actually render. Prevents the offset from drifting into "phantom"
/// territory (M3 from the multi-AI review) when tmux history is shorter than
/// `MAX_PREVIEW_SCROLL`.
///
/// `visible_height` is the rendered output-body height the caller already
/// computed (`PreviewLayout::compute(..).output.height`, shared via
/// `preview_visible_rows`), NOT the raw pane height. Re-deriving it here with a
/// fixed `- 1` would over-count the max offset by a row whenever the inner
/// banner is hidden, leaving a phantom offset that stalls live-follow one row
/// early.
fn clamp_scroll_to_capture(
    scroll_offset: u16,
    captured_lines: usize,
    visible_height: usize,
) -> u16 {
    let real_max = captured_lines.saturating_sub(visible_height) as u16;
    scroll_offset.min(real_max)
}

fn spinner_running(created_at: &DateTime<Utc>) -> &'static str {
    spinners::dots()
        .set_interval(Duration::from_millis(220))
        .offset(session_offset(created_at))
        .current_frame()
}

fn spinner_waiting(created_at: &DateTime<Utc>) -> &'static str {
    spinners::orbit()
        .set_interval(Duration::from_millis(400))
        .offset(session_offset(created_at))
        .current_frame()
}

fn spinner_starting(created_at: &DateTime<Utc>) -> &'static str {
    spinners::breathe()
        .set_interval(Duration::from_millis(180))
        .offset(session_offset(created_at))
        .current_frame()
}

/// Slow `breathe` rattle for a freshly-stopped Idle session. Reuses the
/// same animation as Starting on purpose; differentiation is by color
/// (Starting uses `theme.dimmed`, fresh-idle uses `theme.fresh_idle`).
/// The longer interval reads as "gentle reminder" rather than "actively
/// transitioning". Phase offset uses `idle_entered_at` when available so
/// sessions that just stopped don't all sync to the same frame.
fn spinner_idle_fresh(
    created_at: &DateTime<Utc>,
    idle_entered_at: Option<DateTime<Utc>>,
) -> &'static str {
    let offset_ts = idle_entered_at.unwrap_or(*created_at);
    spinners::breathe()
        .set_interval(Duration::from_millis(280))
        .offset(session_offset(&offset_ts))
        .current_frame()
}

/// Smooth RGB linear interpolation for Kanagawa status pulse modulation.
/// Non-RGB terminal palette colors pass through unchanged so 16/256-color
/// terminals never lose contrast.
fn lerp_rgb(a: Color, b: Color, t: f32) -> Color {
    match (a, b) {
        (Color::Rgb(r1, g1, b1), Color::Rgb(r2, g2, b2)) => {
            let t = t.clamp(0.0, 1.0);
            let mix = |x: u8, y: u8| -> u8 {
                (f32::from(x) + (f32::from(y) - f32::from(x)) * t)
                    .round()
                    .clamp(0.0, 255.0) as u8
            };
            Color::Rgb(mix(r1, r2), mix(g1, g2), mix(b1, b2))
        }
        _ => a,
    }
}

/// Current epoch milliseconds sampled once per render frame so animated status
/// glyphs avoid redundant `SystemTime::now()` syscalls per card.
#[inline]
fn now_epoch_ms() -> u128 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_millis())
}

/// Phase-offset animation tick (in ms) derived from a frame's wall-clock time
/// plus the session's stable phase offset so parallel sessions wave independently.
#[inline]
fn fancy_anim_ms_at(anchor: &DateTime<Utc>, now_ms: u128) -> u128 {
    let phase = (anchor.timestamp_subsec_millis() as u128) * 7
        + (anchor.timestamp().unsigned_abs() as u128) * 131;
    now_ms.wrapping_add(phase)
}

/// Smooth sine wave in `0.0..=1.0` with period `period_ms`.
#[inline]
fn fancy_pulse_at(anchor: &DateTime<Utc>, period_ms: u128, now_ms: u128) -> f32 {
    let phase = (fancy_anim_ms_at(anchor, now_ms) % period_ms) as f32 / period_ms as f32;
    0.5 - 0.5 * (phase * std::f32::consts::TAU).cos()
}

/// Bold, full-diameter 1-cell circle/spinner/ring status indicators for 2-line
/// sidebar cards. Uses only circle glyphs native to JetBrains Mono & Menlo
/// (`○`, `◔`, `◕`, `◉`, `◎`, `◌`, `●`) so every status frame shares identical
/// 1-cell center alignment without macOS Apple Symbols fallback stretching.
fn fancy_running_indicator_at(
    created_at: &DateTime<Utc>,
    now_ms: u128,
    theme: &Theme,
) -> (&'static str, Style) {
    const FRAMES: [&str; 4] = ["◔", "◕", "◉", "◎"];
    let idx = ((fancy_anim_ms_at(created_at, now_ms) / 180) as usize) % FRAMES.len();
    let t = fancy_pulse_at(created_at, 2000, now_ms);
    let col = lerp_rgb(theme.running, theme.branch, t * 0.45);
    (FRAMES[idx], Style::default().fg(col).bold())
}

fn fancy_waiting_indicator_at(
    created_at: &DateTime<Utc>,
    now_ms: u128,
    theme: &Theme,
) -> (&'static str, Style) {
    const FRAMES: [&str; 2] = ["◉", "◎"];
    let idx = ((fancy_anim_ms_at(created_at, now_ms) / 420) as usize) % FRAMES.len();
    let t = fancy_pulse_at(created_at, 1600, now_ms);
    let col = lerp_rgb(theme.waiting, theme.title, t * 0.5);
    (FRAMES[idx], Style::default().fg(col).bold())
}

fn fancy_starting_indicator_at(
    created_at: &DateTime<Utc>,
    now_ms: u128,
    theme: &Theme,
) -> (&'static str, Style) {
    const FRAMES: [&str; 4] = ["○", "◔", "◕", "◎"];
    let idx = ((fancy_anim_ms_at(created_at, now_ms) / 180) as usize) % FRAMES.len();
    let t = fancy_pulse_at(created_at, 1600, now_ms);
    let col = lerp_rgb(theme.accent, theme.branch, t * 0.4);
    (FRAMES[idx], Style::default().fg(col).bold())
}

fn fancy_unread_indicator_at(
    created_at: &DateTime<Utc>,
    now_ms: u128,
    theme: &Theme,
) -> (&'static str, Style) {
    let t = fancy_pulse_at(created_at, 2000, now_ms);
    let col = lerp_rgb(theme.unread, theme.text, t * 0.25);
    (ICON_UNREAD, Style::default().fg(col).bold())
}

fn fancy_idle_fresh_indicator_at(
    created_at: &DateTime<Utc>,
    idle_entered_at: Option<DateTime<Utc>>,
    idle_age: Option<Duration>,
    idle_decay_window: Duration,
    now_ms: u128,
    theme: &Theme,
) -> (&'static str, Style) {
    const FRAMES: [&str; 2] = ["◉", "○"];
    let anchor = idle_entered_at.unwrap_or(*created_at);
    let idx = ((fancy_anim_ms_at(&anchor, now_ms) / 480) as usize) % FRAMES.len();
    let base = theme.idle_color_at_age(idle_age, idle_decay_window);
    (FRAMES[idx], Style::default().fg(base).bold())
}

fn fancy_error_indicator_at(
    created_at: &DateTime<Utc>,
    now_ms: u128,
    theme: &Theme,
) -> (&'static str, Style) {
    const FRAMES: [&str; 2] = ["✕", "!"];
    let idx = ((fancy_anim_ms_at(created_at, now_ms) / 420) as usize) % FRAMES.len();
    let t = fancy_pulse_at(created_at, 1400, now_ms);
    let col = lerp_rgb(theme.error, theme.waiting, t * 0.25);
    (FRAMES[idx], Style::default().fg(col).bold())
}

#[cfg(test)]
fn fancy_running_indicator(created_at: &DateTime<Utc>, theme: &Theme) -> (&'static str, Style) {
    fancy_running_indicator_at(created_at, now_epoch_ms(), theme)
}

#[cfg(test)]
fn fancy_waiting_indicator(created_at: &DateTime<Utc>, theme: &Theme) -> (&'static str, Style) {
    fancy_waiting_indicator_at(created_at, now_epoch_ms(), theme)
}

#[cfg(test)]
fn fancy_starting_indicator(created_at: &DateTime<Utc>, theme: &Theme) -> (&'static str, Style) {
    fancy_starting_indicator_at(created_at, now_epoch_ms(), theme)
}

#[cfg(test)]
fn fancy_unread_indicator(created_at: &DateTime<Utc>, theme: &Theme) -> (&'static str, Style) {
    fancy_unread_indicator_at(created_at, now_epoch_ms(), theme)
}

#[cfg(test)]
fn fancy_idle_fresh_indicator(
    created_at: &DateTime<Utc>,
    idle_entered_at: Option<DateTime<Utc>>,
    idle_age: Option<Duration>,
    idle_decay_window: Duration,
    theme: &Theme,
) -> (&'static str, Style) {
    fancy_idle_fresh_indicator_at(
        created_at,
        idle_entered_at,
        idle_age,
        idle_decay_window,
        now_epoch_ms(),
        theme,
    )
}

#[cfg(test)]
fn fancy_error_indicator(created_at: &DateTime<Utc>, theme: &Theme) -> (&'static str, Style) {
    fancy_error_indicator_at(created_at, now_epoch_ms(), theme)
}

/// Pick the structured view row icon for a session instance. Centralizes the
/// archive/snooze override that kills the live spinner for sunk rows so the
/// list reads as parked instead of "still alive." Exposed at crate visibility
/// so tests can pin the override behavior without going through the full
/// render pipeline.
pub(crate) fn agent_row_icon(inst: &crate::session::Instance) -> &'static str {
    // A dormant (idle-reaped, resumable) structured worker gets its own glyph,
    // taking precedence over the raw status but still yielding to the
    // archived/snoozed/trashed sink override below. See #2250.
    let icon = if inst.is_shown_dormant() {
        ICON_DORMANT
    } else {
        match inst.status {
            Status::Running => spinner_running(&inst.created_at),
            Status::Waiting => spinner_waiting(&inst.created_at),
            Status::Idle => ICON_IDLE,
            Status::Unknown => ICON_UNKNOWN,
            Status::Stopped => ICON_STOPPED,
            Status::Error => ICON_ERROR,
            Status::Starting => spinner_starting(&inst.created_at),
            Status::Deleting => ICON_DELETING,
            Status::Creating => spinner_starting(&inst.created_at),
        }
    };
    // Error and Deleting are live operation states set by this TUI (a failed
    // or in-flight permanent delete), not stale persisted pane statuses, so
    // they punch through the sunk-row mask below; swallowing them left a
    // failed Empty Trash indistinguishable from a healthy trash row.
    if matches!(inst.status, Status::Error | Status::Deleting) {
        return icon;
    }
    if inst.is_archived() || inst.is_snoozed() || inst.is_trashed() {
        ICON_STOPPED
    } else {
        icon
    }
}

/// Compact identity shown at the left of the regular footer. The session row
/// deliberately stays title-first; the footer is a better home for secondary
/// context such as which agent owns the selected session and what state it is
/// in. Detail is a short branch name when available, otherwise the profile.
#[derive(Debug, Clone, PartialEq, Eq)]
struct FooterSessionContext {
    agent: Cow<'static, str>,
    state: &'static str,
    detail: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum FooterContextDensity {
    Agent,
    AgentState,
    Full,
}

fn pretty_agent_name(raw: &str) -> Cow<'static, str> {
    match raw {
        "claude" | "claude-code" => Cow::Borrowed("Claude"),
        "codex" => Cow::Borrowed("Codex"),
        "opencode" => Cow::Borrowed("OpenCode"),
        "aoe-agent" => Cow::Borrowed("AoE Agent"),
        "omp" => Cow::Borrowed("OMP"),
        "qwen" => Cow::Borrowed("Qwen"),
        "kiro" | "kiro-cli" => Cow::Borrowed("Kiro"),
        _ => Cow::Owned(
            raw.split(['-', '_'])
                .filter(|part| !part.is_empty())
                .map(|part| {
                    let mut chars = part.chars();
                    match chars.next() {
                        Some(first) => first.to_uppercase().collect::<String>() + chars.as_str(),
                        None => String::new(),
                    }
                })
                .collect::<Vec<_>>()
                .join(" "),
        ),
    }
}

/// Stable destination identity for the live-send badge. All inputs come from
/// the in-memory session and target captured on entry, so rendering the badge
/// never probes the pane or adds work to keystroke dispatch.
fn live_send_destination_label(
    target: &live_send::LiveSendTarget,
    inst: Option<&crate::session::Instance>,
) -> String {
    let (pretty, fallback) = match target {
        live_send::LiveSendTarget::Agent => (
            inst.map(|inst| pretty_agent_name(inst.agent_name.as_deref().unwrap_or(&inst.tool)))
                .unwrap_or(Cow::Borrowed("Agent")),
            "Agent",
        ),
        live_send::LiveSendTarget::Terminal => (Cow::Borrowed("Terminal"), "Terminal"),
        live_send::LiveSendTarget::ContainerTerminal => (Cow::Borrowed("Container"), "Container"),
        live_send::LiveSendTarget::Tool(name) => (pretty_agent_name(name), "Tool"),
    };
    let label = if pretty.is_empty() {
        fallback
    } else {
        pretty.as_ref()
    };
    truncate_to_width(&label.to_uppercase(), 14)
}

fn footer_session_context(inst: &crate::session::Instance) -> FooterSessionContext {
    let raw_agent = inst.agent_name.as_deref().unwrap_or(&inst.tool);
    let pretty_agent = pretty_agent_name(raw_agent);
    let agent = if unicode_width::UnicodeWidthStr::width(pretty_agent.as_ref()) > 14 {
        Cow::Owned(truncate_to_width(pretty_agent.as_ref(), 14))
    } else {
        pretty_agent
    };
    let state = if inst.is_trashed() {
        "Trashed"
    } else if inst.is_archived() {
        "Archived"
    } else if inst.is_snoozed() {
        "Snoozed"
    } else if inst.is_shown_dormant() {
        "Dormant"
    } else {
        match inst.status {
            Status::Running => "Running",
            Status::Waiting => "Waiting",
            Status::Idle => "Idle",
            Status::Unknown => "Unknown",
            Status::Stopped => "Stopped",
            Status::Error => "Error",
            Status::Starting => "Starting",
            Status::Deleting => "Deleting",
            Status::Creating => "Creating",
        }
    };
    let branch = inst
        .worktree_info
        .as_ref()
        .map(|w| w.branch.as_str())
        .or_else(|| inst.workspace_info.as_ref().map(|w| w.branch.as_str()))
        .filter(|branch| !branch.is_empty())
        .map(|branch| truncate_to_width(branch.rsplit('/').next().unwrap_or(branch), 12));
    let detail = branch.or_else(|| {
        (!inst.source_profile.is_empty())
            .then(|| format!("@{}", truncate_to_width(inst.source_profile.as_str(), 11)))
    });

    FooterSessionContext {
        agent,
        state,
        detail,
    }
}

fn footer_context_density(
    context: &FooterSessionContext,
    max_width: usize,
) -> Option<FooterContextDensity> {
    let agent_width = 2 + unicode_width::UnicodeWidthStr::width(context.agent.as_ref());
    let state_width = agent_width + 3 + context.state.len();
    let full_width = state_width
        + context.detail.as_deref().map_or(0, |detail| {
            3 + unicode_width::UnicodeWidthStr::width(detail)
        });

    if context.detail.is_some() && full_width <= max_width {
        Some(FooterContextDensity::Full)
    } else if state_width <= max_width {
        Some(FooterContextDensity::AgentState)
    } else if agent_width <= max_width {
        Some(FooterContextDensity::Agent)
    } else {
        None
    }
}

/// Append the selected row's `last_error` (in red) to a shelf placeholder's
/// lines when the row sits in `Status::Error`. A failed permanent delete
/// parks a trashed/archived row exactly here (`apply_deletion_results`);
/// without this the calm placeholder swallowed the failure entirely.
fn push_shelf_error_lines(
    lines: &mut Vec<Line<'static>>,
    inst: Option<&crate::session::Instance>,
    theme: &Theme,
) {
    let Some(error) = inst
        .filter(|i| i.status == Status::Error)
        .and_then(|i| i.last_error.as_deref())
    else {
        return;
    };
    lines.push(Line::from(""));
    lines.push(Line::from(Span::styled(
        "Error:",
        Style::default().fg(theme.error).bold(),
    )));
    for l in error.split('\n') {
        lines.push(Line::from(Span::styled(
            l.to_string(),
            Style::default().fg(theme.error),
        )));
    }
}

/// Compact display code for a profile name, used by the per-row profile tag
/// in all-profiles view where the full name is too wide.
///
/// Hyphen/underscore-delimited names collapse to their segment initials
/// (`forit-backup` becomes `fb`); single-segment names take their first three
/// chars (`default` becomes `def`). Always lowercased, capped at four chars.
/// The mapping is per-name and deterministic, so two profiles that collapse to
/// the same code render identically; the full name still shows in a filtered
/// view's list title and in the New/Restart dialogs.
/// Per-row tag content plus the mode's max content width. The renderer
/// right-pads `content` to `max_width` so the bracket span is fixed-width
/// across rows (`[fb  ]` vs `[def ]`), keeping the activity column from
/// reflowing as tag widths vary. `compute_row_tag` truncates each variant
/// to the same cap it carries here, so `rendered()` never truncates.
pub(crate) struct RowTag {
    pub content: String,
    pub max_width: usize,
}

const BRANCH_TAG_WIDTH: usize = 12;

impl RowTag {
    pub fn rendered(&self) -> String {
        format!("[{:<width$}]", self.content, width = self.max_width)
    }
}

/// Compact 1-cell sidebar icon identifying which agent CLI backs a chat row
/// (`▲` Antigravity, `✻` Claude, `⬡` Codex/ChatGPT, `✦` Gemini, etc.). Returns
/// an empty string if `tool` is blank so callers can omit the icon cleanly.
pub(crate) fn agent_sidebar_badge(tool: &str) -> &'static str {
    let trimmed = tool.trim();
    if trimmed.is_empty() {
        return "";
    }
    match trimmed {
        "antigravity" => "▲",
        "claude" => "✻",
        "codex" => "⬡",
        "gemini" => "✦",
        "opencode" => "◈",
        "pi" => "◬",
        "vibe" => "∿",
        "copilot" => "◉",
        "cursor" => "➤",
        "amp" => "⌁",
        "kimi" => "☽",
        "kiro" => "✧",
        "qwen" => "⬢",
        "hermes" => "⟡",
        "omp" => "◎",
        "droid" => "▣",
        "aoe-agent" => "♛",
        "shell" => "$",
        _ => "◇",
    }
}

fn agent_badge_style(tool: &str, muted: bool, theme: &Theme) -> Style {
    if muted {
        return Style::default().fg(theme.dimmed);
    }
    let color = match tool.trim() {
        "antigravity" => theme.accent,
        "claude" => theme.waiting,
        "codex" => theme.running,
        "gemini" => theme.branch,
        "opencode" | "aoe-agent" => theme.title,
        "copilot" | "omp" => theme.group,
        "cursor" | "droid" => theme.help_key,
        "kimi" | "hermes" => theme.sandbox,
        "qwen" => theme.accent,
        "pi" | "kiro" | "amp" | "vibe" => theme.hint,
        "shell" => theme.terminal_active,
        _ => theme.dimmed,
    };
    Style::default().fg(color)
}

/// Compute the per-row tag for a given instance + mode, or `None` when the
/// row should not render a tag in this context.
///
/// `Auto` only renders in all-profiles view (no `active_profile`). Other
/// modes always render when their content is available (e.g. `Branch`
/// returns `None` for sessions without branch metadata).
pub(crate) fn compute_row_tag(
    inst: &crate::session::Instance,
    mode: RowTagMode,
    in_all_profiles_view: bool,
) -> Option<RowTag> {
    match mode {
        RowTagMode::None => None,
        RowTagMode::Auto => {
            if !in_all_profiles_view {
                return None;
            }
            let code = profile_short_code(&inst.source_profile);
            if code.is_empty() {
                None
            } else {
                Some(RowTag {
                    content: code,
                    max_width: 4,
                })
            }
        }
        RowTagMode::Profile => {
            let code = profile_short_code(&inst.source_profile);
            if code.is_empty() {
                None
            } else {
                Some(RowTag {
                    content: code,
                    max_width: 4,
                })
            }
        }
        RowTagMode::Sandbox => {
            if inst.is_sandboxed() {
                Some(RowTag {
                    content: "sb".to_string(),
                    max_width: 2,
                })
            } else {
                None
            }
        }
        RowTagMode::Branch => branch_row_tag(inst),
    }
}

fn branch_row_tag(inst: &crate::session::Instance) -> Option<RowTag> {
    if let Some(ws) = &inst.workspace_info {
        workspace_branch_row_tag(&ws.branch, ws.repos.len())
    } else {
        inst.worktree_info
            .as_ref()
            .and_then(|w| branch_tag_content(&w.branch, BRANCH_TAG_WIDTH))
            .map(|content| RowTag {
                content,
                max_width: BRANCH_TAG_WIDTH,
            })
    }
}

fn workspace_branch_row_tag(branch: &str, repo_count: usize) -> Option<RowTag> {
    let suffix = format!("+{repo_count}");
    let suffix_width = suffix.chars().count();
    if suffix_width >= BRANCH_TAG_WIDTH {
        return Some(RowTag {
            content: suffix.chars().take(BRANCH_TAG_WIDTH).collect(),
            max_width: BRANCH_TAG_WIDTH,
        });
    }

    let branch_width = BRANCH_TAG_WIDTH - suffix_width;
    branch_tag_content(branch, branch_width).map(|mut content| {
        content.push_str(&suffix);
        RowTag {
            content,
            max_width: BRANCH_TAG_WIDTH,
        }
    })
}

fn branch_tag_content(branch: &str, max_width: usize) -> Option<String> {
    let last = branch.rsplit('/').next().unwrap_or("");
    let trimmed: String = last.chars().take(max_width).collect();
    if trimmed.is_empty() {
        None
    } else {
        Some(trimmed)
    }
}

pub(crate) fn profile_short_code(profile: &str) -> String {
    let segments: Vec<&str> = profile
        .split(['-', '_'])
        .filter(|s| !s.is_empty())
        .collect();
    let code: String = match segments.as_slice() {
        [] => String::new(),
        [single] => single.chars().take(3).collect(),
        many => many
            .iter()
            .filter_map(|s| s.chars().next())
            .take(4)
            .collect(),
    };
    code.to_lowercase()
}

/// Format a timestamp as a compact relative age (e.g. `3m`, `2h`, `4d`, `2mo`)
/// relative to a caller-supplied `now` so per-frame sidebar loops sample the
/// clock once. Returns an empty borrowed string for `None`.
fn format_relative_age_at(ts: Option<DateTime<Utc>>, now: DateTime<Utc>) -> Cow<'static, str> {
    let Some(ts) = ts else {
        return Cow::Borrowed("");
    };
    let secs = (now - ts).num_seconds();
    if secs < 60 {
        return Cow::Borrowed("<1m");
    }
    let mins = secs / 60;
    if mins < 60 {
        return Cow::Owned(format!("{}m", mins));
    }
    let hours = mins / 60;
    if hours < 24 {
        return Cow::Owned(format!("{}h", hours));
    }
    let days = hours / 24;
    if days < 30 {
        return Cow::Owned(format!("{}d", days));
    }
    let months = days / 30;
    Cow::Owned(format!("{}mo", months))
}

/// Format a timestamp as a compact relative age (e.g. `3m`, `2h`, `4d`, `2mo`).
/// Returns an empty string for `None` so callers can unconditionally substitute
/// the result without guarding for absence.
#[cfg(test)]
fn format_relative_age(ts: Option<DateTime<Utc>>) -> String {
    format_relative_age_at(ts, Utc::now()).into_owned()
}

/// Format a remaining snooze duration as a compact countdown string that
/// fits in the `LAST_ACTIVITY_SLOT` (e.g. `23m`, `1h`, `5d`). Falls back
/// to `<1m` for sub-minute remainders so the user sees "about to wake"
/// rather than an empty slot. Picker tops out at 1 week; validator cap
/// is 30 days, so the day branch handles up to ~30d.
fn format_snooze_remaining(delta: chrono::Duration) -> Cow<'static, str> {
    let secs = delta.num_seconds();
    if secs < 60 {
        return Cow::Borrowed("<1m");
    }
    let mins = secs / 60;
    if mins < 60 {
        return Cow::Owned(format!("{}m", mins));
    }
    let hours = mins / 60;
    if hours < 24 {
        return Cow::Owned(format!("{}h", hours));
    }
    let days = hours / 24;
    Cow::Owned(format!("{}d", days))
}

/// Minimum column width required to render the last-activity column.
/// When the session list is narrower than this, the column is hidden entirely.
/// Compared against `inner.width` (list pane minus 2-char border), so this is
/// effectively `home_list_width - 2`. Keeping it at 30 lets the column appear
/// for users who set `home_list_width` in the 35–45 range (the common narrow-
/// pane setting) and for mobile clients with tight pane widths; the 6-char
/// age slot plus ~24 chars for title/branch still fits comfortably.
///
/// Width reserved for the right-aligned last-activity column:
/// 5 chars for the label (e.g. `"<1m"`, `"30mo"`) + 1 char left padding.
const LAST_ACTIVITY_SLOT: usize = 6;

/// Trailing gap between the activity slot (or terminal-mode badge) and the
/// pane's right border. One cell looks consistent with the breathing room
/// other ratatui widgets leave around the rounded border without burning
/// horizontal budget on narrow panes.
const LAST_ACTIVITY_RIGHT_MARGIN: usize = 1;

const SELECTED_ROW_CONTRAST_RATIO: f32 = 3.0;

/// Cell bounding rectangle covered by a Kitty graphics `AgentIconSlot`.
fn slot_rect(slot: &crate::tui::agent_icons::AgentIconSlot) -> Rect {
    let (width, height) = if slot.icon_id == crate::tui::agent_icons::ICON_GATO_HERO_ID {
        (
            crate::tui::agent_icons::KITTY_BRAND_HERO_COLS,
            crate::tui::agent_icons::KITTY_BRAND_HERO_ROWS,
        )
    } else {
        (crate::tui::agent_icons::KITTY_ICON_COLS as u16, 1)
    };
    Rect::new(slot.x, slot.y, width, height)
}

/// Returns `true` when `slot`'s Kitty graphics placement intersects `rect`.
/// Used to keep non-occluded sidebar icons visible around floating popups
/// (such as `lazygit_popup`) while preventing occluded PNGs from bleeding over
/// the popup surface.
fn slot_intersects_rect(slot: &crate::tui::agent_icons::AgentIconSlot, rect: Rect) -> bool {
    rect.width > 0 && rect.height > 0 && slot_rect(slot).intersects(rect)
}

/// Returns `true` when any cell covered by `slot`'s Kitty graphics placement
/// falls inside the rendered `ContextMenuDialog` rect. Used to keep
/// non-occluded sidebar icons visible while a small right-click popup is open
/// without letting occluded PNGs bleed over the menu.
fn slot_intersects_context_menu(
    slot: &crate::tui::agent_icons::AgentIconSlot,
    menu: &crate::tui::dialogs::ContextMenuDialog,
) -> bool {
    let rect = slot_rect(slot);
    for dy in 0..rect.height {
        let y = rect.y.saturating_add(dy);
        for dx in 0..rect.width {
            let x = rect.x.saturating_add(dx);
            if !menu.click_is_outside(x, y) {
                return true;
            }
        }
    }
    false
}

fn selected_row_style(style: Style, theme: &Theme) -> Style {
    let Some(fg) = style.fg else {
        return style.fg(theme.text).bold();
    };
    if has_min_contrast(fg, theme.session_selection, SELECTED_ROW_CONTRAST_RATIO) {
        style.bold()
    } else {
        style.fg(theme.text).bold()
    }
}

/// Decide where the right-aligned activity column lives on a session row.
///
/// `prefix_width` is the display width of the spans already pushed (indent,
/// icon, title, optional branch info). `list_width` is the inner width of
/// the list pane. `badge_width` is 0 when no terminal-mode badge follows
/// the column, otherwise the badge string's length.
///
/// Returns `Some(pad_len)` if the column fits with `LAST_ACTIVITY_SLOT` for
/// the value, the badge after, and `LAST_ACTIVITY_RIGHT_MARGIN` of trailing
/// space. The padding is what the row should push between the prefix and
/// the column to right-align it. `None` means the row is too wide and the
/// column should be skipped entirely (the title takes priority).
fn activity_column_padding(
    prefix_width: usize,
    list_width: u16,
    badge_width: usize,
) -> Option<usize> {
    let trailing = LAST_ACTIVITY_SLOT + badge_width + LAST_ACTIVITY_RIGHT_MARGIN;
    let total = prefix_width.checked_add(trailing)?;
    if total <= list_width as usize {
        Some(list_width as usize - total)
    } else {
        None
    }
}

/// Format a compact 1-line sidebar badge ` [ssh:<host>]` fitting within
/// `max_badge_width` columns (capped so a long FQDN never eats the row).
/// Returns `None` when not even a 1-cell truncated host fits.
fn format_compact_ssh_badge(host: &str, max_badge_width: usize) -> Option<String> {
    const OVERHEAD: usize = 7; // " [ssh:" (6) + "]" (1)
    const MAX_HOST_COLS: usize = 16;
    let trimmed = host.trim();
    if trimmed.is_empty() || max_badge_width <= OVERHEAD {
        return None;
    }
    let host_budget = (max_badge_width - OVERHEAD).min(MAX_HOST_COLS);
    let shown = truncate_to_width(trimmed, host_budget);
    if shown.is_empty() {
        return None;
    }
    Some(format!(" [ssh:{shown}]"))
}

/// Compact remote folder display for the 2-line SSH card subtitle (e.g. `"~"` ->
/// `"~"`, `"~/app"` -> `"~/app"`, `"/srv/work/backend"` -> `"backend"`).
/// Omits the folder when it duplicates `title`.
fn compact_remote_folder<'a>(remote_path: &'a str, title: &str) -> &'a str {
    let trimmed = remote_path.trim().trim_end_matches('/');
    let label = if trimmed.is_empty() || trimmed == "~" {
        "~"
    } else if let Some(rest) = trimmed.strip_prefix("~/") {
        if !rest.contains('/') {
            trimmed
        } else {
            rest.rsplit('/').next().unwrap_or(trimmed)
        }
    } else {
        trimmed.rsplit('/').next().unwrap_or(trimmed)
    };
    if label == title {
        ""
    } else {
        label
    }
}

impl HomeView {
    pub fn render(
        &mut self,
        frame: &mut Frame,
        area: Rect,
        theme: &Theme,
        update_info: Option<&UpdateInfo>,
        update_status: Option<&str>,
        image_update: Option<&ImageUpdate>,
    ) {
        // Start each frame with no footer buttons and no sidebar
        // collapse/expand hit rects; the home-view render paths
        // (`render_status_bar`, `render_list` / `render_collapsed_strip`)
        // repopulate them. The takeover views (settings/diff/serve) return
        // before those run, so clearing here keeps a stale rect from a prior
        // home frame from swallowing a click on the diff/serve surface (the
        // collapse handler runs ahead of `hit_diff`). The live-send banner
        // likewise replaces the footer, leaving the list empty.
        self.footer_buttons.clear();
        self.tips_badge_rect = None;
        self.collapse_button_area = Rect::default();
        self.expand_strip_area = Rect::default();
        self.agent_icon_slots.clear();
        self.last_render_area = area;

        // Settings view takes over the whole screen
        if let Some(ref mut settings) = self.settings_view {
            self.divider_col = None;
            self.main_area_width = 0;
            settings.render(frame, area, theme);
            // Render unsaved changes confirmation dialog over settings
            if self.settings_close_confirm {
                if let Some(dialog) = &mut self.confirm_dialog {
                    dialog.render(frame, area, theme);
                }
            }
            return;
        }

        // Diff view takes over the whole screen
        if self.diff_view.is_some() {
            self.preview_area = Rect::default();
            self.preview_pane_area = Rect::default();
            self.preview_outer_area = Rect::default();
            self.diff_area = self.active_diff_area(area);
        }
        if let Some(ref mut diff) = self.diff_view {
            // Compute diff for selected file if not cached
            let _ = diff.get_current_diff();
            if diff.selected_file_is_markdown() {
                let _ = diff.get_current_file_contents();
            }

            // No list/preview divider exists while the diff takeover owns
            // the screen; clear it so a stale value from the previous frame
            // can't hit-test as draggable.
            self.divider_col = None;
            self.main_area_width = 0;

            diff.render(frame, area, theme);
            return;
        }

        // Inline media previewer takes over the whole screen only in Full mode;
        // Docked mode renders side-by-side beside the live chat in render_preview.
        if self.media_preview.as_ref().is_some_and(|m| m.is_full()) {
            self.divider_col = None;
            self.main_area_width = 0;
            if let Some(ref mut media) = self.media_preview {
                media.render(frame, area, theme);
            }
            return;
        }

        // Serve view takes over the whole screen
        #[cfg(feature = "serve")]
        if let Some(ref serve) = self.serve_view {
            self.divider_col = None;
            self.main_area_width = 0;
            serve.render(frame, area, theme);
            return;
        }

        // Layout: full-height main panes + optional persistent update banner at
        // bottom. Transient `update_status` toasts ("Reviving session...",
        // "Copied", etc.) are painted as a non-layout-shifting floating pill so
        // they NEVER shrink `content_area` / `preview_pane_area` height by 1
        // row (preventing 41->40->41 SIGWINCH bounces on the right-hand preview).
        let has_persistent_banner = update_info.is_some() || image_update.is_some();
        let (content_area, update_bar_area) = if has_persistent_banner {
            let main_chunks = Layout::default()
                .direction(Direction::Vertical)
                .constraints([Constraint::Min(0), Constraint::Length(1)])
                .split(area);
            (main_chunks[0], Some(main_chunks[1]))
        } else {
            (area, None)
        };

        // The diagnostics strip docks under the session-list column (see
        // `diagnostics_dock`) so it stays narrow and the preview keeps its full
        // height.
        let available_width = content_area.width;
        self.main_area_width = available_width;
        // Smooth cubic ease-out width glide when toggling sidebar collapse/expand.
        // While sliding, interpolate between COLLAPSED_STRIP_WIDTH and
        // effective_list_width and skip Kitty sidebar icons to avoid spam.
        let animated_sidebar_w = self.sidebar_animated_width(available_width);
        if let Some(anim_w) = animated_sidebar_w {
            if anim_w <= responsive::COLLAPSED_STRIP_WIDTH.saturating_add(2) {
                self.divider_col = None;
                let chunks = Layout::default()
                    .direction(Direction::Horizontal)
                    .constraints([Constraint::Length(anim_w), Constraint::Min(0)])
                    .split(content_area);
                self.list_area = Rect::default();
                self.list_inner_area = Rect::default();
                self.list_row_to_item.clear();
                self.shelf_inner_area = Rect::default();
                self.shelf_row_to_item.clear();
                let strip_col = self.diagnostics_dock(frame, chunks[0], theme);
                self.render_collapsed_strip(frame, strip_col, theme);
                if !self.sidebar_collapsed {
                    self.expand_strip_area = Rect::default();
                }
                self.render_preview(frame, chunks[1], theme, PaneLayout::Collapsed);
            } else {
                let chunks = Layout::default()
                    .direction(Direction::Horizontal)
                    .constraints([
                        Constraint::Length(anim_w),
                        Constraint::Length(1),
                        Constraint::Min(responsive::PREVIEW_MIN_WIDTH),
                    ])
                    .split(content_area);
                frame.render_widget(
                    Block::default().style(Style::default().bg(theme.background)),
                    chunks[1],
                );
                let list_rect = self.diagnostics_dock(frame, chunks[0], theme);
                self.render_list(frame, list_rect, theme, PaneLayout::SideBySide);
                if self.sidebar_collapsed {
                    // Sliding closed: treat the shrinking sidebar as the
                    // click-to-expand strip and prevent hidden list hit-tests.
                    self.divider_col = None;
                    self.collapse_button_area = Rect::default();
                    self.expand_strip_area = list_rect;
                    self.list_area = Rect::default();
                    self.list_inner_area = Rect::default();
                    self.list_row_to_item.clear();
                    self.shelf_inner_area = Rect::default();
                    self.shelf_row_to_item.clear();
                } else {
                    self.divider_col = Some(chunks[1].x);
                }
                self.render_preview(frame, chunks[2], theme, PaneLayout::SideBySide);
            }
            // Skip all Kitty graphics placements while sliding horizontally so
            // icons/heroes never jitter or spam Kitty protocol frames.
            self.agent_icon_slots.clear();
        } else if self.sidebar_collapsed {
            self.divider_col = None;
            let strip_width = responsive::COLLAPSED_STRIP_WIDTH.min(available_width);
            let chunks = Layout::default()
                .direction(Direction::Horizontal)
                .constraints([Constraint::Length(strip_width), Constraint::Min(0)])
                .split(content_area);
            // The full list isn't drawn, so its hit-test rects would
            // otherwise keep last frame's values and a click in the now-
            // preview area could resolve to an invisible list row (and
            // switch the live target). Zero them so mouse hit-testing can't
            // target the hidden sidebar; `render` already cleared the
            // collapse button rect, and the strip sets its own.
            self.list_area = Rect::default();
            self.list_inner_area = Rect::default();
            self.list_row_to_item.clear();
            self.shelf_inner_area = Rect::default();
            self.shelf_row_to_item.clear();
            // Preview keeps full height; the strip docks under the collapsed
            // list column.
            let strip_col = self.diagnostics_dock(frame, chunks[0], theme);
            self.render_collapsed_strip(frame, strip_col, theme);
            self.render_preview(frame, chunks[1], theme, PaneLayout::Collapsed);
        } else if available_width < responsive::STACKED_BREAKPOINT {
            let main_height = content_area.height;
            let list_height = responsive::stacked_list_height(main_height);
            let chunks = Layout::default()
                .direction(Direction::Vertical)
                .constraints([
                    Constraint::Length(list_height),
                    Constraint::Min(responsive::STACKED_PREVIEW_MIN),
                ])
                .split(content_area);

            // Stacked layout has no vertical divider; only the side-by-side
            // path exposes the resize-by-drag affordance.
            self.divider_col = None;

            // Stacked: the list is on top with the preview below, so there is no
            // list column to dock under; the strip spans the list's width above
            // the preview.
            let list_rect = self.diagnostics_dock(frame, chunks[0], theme);
            self.render_list(frame, list_rect, theme, PaneLayout::Stacked);
            self.render_preview(frame, chunks[1], theme, PaneLayout::Stacked);
        } else {
            // Side-by-side: cap list width so the 1-col floating gutter and
            // preview pane keep the usability floor (PREVIEW_MIN_WIDTH).
            let effective_list_width = self.effective_list_width_for(available_width);
            let chunks = Layout::default()
                .direction(Direction::Horizontal)
                .constraints([
                    Constraint::Length(effective_list_width),
                    Constraint::Length(1),
                    Constraint::Min(responsive::PREVIEW_MIN_WIDTH),
                ])
                .split(content_area);

            // Paint the 1-column floating gutter between the left sidebar card
            // and the right preview card in the deep Kanagawa ink background,
            // and keep that gutter column draggable as the resize divider.
            frame.render_widget(
                Block::default().style(Style::default().bg(theme.background)),
                chunks[1],
            );
            self.divider_col = Some(chunks[1].x);

            // Strip docks under the list column; the preview keeps full height.
            let list_rect = self.diagnostics_dock(frame, chunks[0], theme);
            self.render_list(frame, list_rect, theme, PaneLayout::SideBySide);
            self.render_preview(frame, chunks[2], theme, PaneLayout::SideBySide);
        }

        if let Some(update_area) = update_bar_area {
            self.render_update_bar(
                frame,
                update_area,
                theme,
                update_info,
                update_status,
                image_update,
            );
        } else if let Some(status) = update_status {
            self.render_transient_toast_overlay(frame, area, theme, status);
        }

        // Render dialogs on top
        if self.show_help {
            let live_on_enter = self.help_live_on_enter_cached.unwrap_or(matches!(
                self.profile_default_attach_mode,
                crate::session::AttachMode::LiveSend
            ));
            HelpOverlay::render(
                frame,
                area,
                theme,
                self.sort_order,
                self.strict_hotkeys,
                live_on_enter,
                &mut self.help_scroll,
            );
        }

        // Each Option<Dialog> field on HomeView gets the same render dispatch:
        // if present, call render(frame, area, theme). Macro-collapsed to keep
        // the list of active dialog types in one place — adding a new dialog
        // means adding one line here, not stamping out another five-line
        // if-let block.
        // `&mut self.$field` so dialogs whose `render` captures screen
        // rects on the struct (currently `unified_delete_dialog` for
        // clickable Yes/No buttons) can mutate self. Dialogs with
        // `&self` render methods still work; Rust auto-derefs the
        // mutable borrow.
        let mut modal_open = self.show_help;
        macro_rules! render_dialogs {
            ($($field:ident),* $(,)?) => {
                $(
                    if let Some(dialog) = &mut self.$field {
                        modal_open = true;
                        dialog.render(frame, area, theme);
                    }
                )*
            };
        }

        render_dialogs!(
            new_dialog,
            confirm_dialog,
            unified_delete_dialog,
            group_delete_options_dialog,
            rename_dialog,
            worktree_name_dialog,
            restart_dialog,
            hooks_install_dialog,
            volume_ignores_glob_dialog,
            repo_trust_dialog,
            intro_dialog,
            no_agents_dialog,
            changelog_dialog,
            telemetry_consent_dialog,
            tips_dialog,
            info_dialog,
            snooze_duration_dialog,
            profile_picker_dialog,
            group_picker_dialog,
            sort_picker_dialog,
            attach_project_dialog,
            project_session_picker_dialog,
            projects_dialog,
            plugin_manager_dialog,
            skills_manager_dialog,
            command_palette,
            tool_picker_dialog,
            send_message_dialog,
            permission_response_dialog,
            update_confirm_dialog,
            session_memory_dialog,
            memory_target_dialog,
        );
        // The fleet view renders the last published snapshot; it never
        // rebuilds an index or touches git from here.
        if let Some(dialog) = &mut self.fleet_dialog {
            modal_open = true;
            let snapshot = std::sync::Arc::clone(&self.fleet_snapshot);
            dialog.render(frame, area, theme, &snapshot);
        }
        if let Some(dialog) = &mut self.agent_chat_dialog {
            modal_open = true;
            dialog.render(frame, area, theme);
        }
        if let Some(dialog) = &mut self.ask_agent_dialog {
            modal_open = true;
            dialog.render(frame, area, theme);
        }
        // context_menu renders last so its small popup sits on top of any
        // underlying dialog (e.g. an info dialog opened by a gated
        // rename/delete attempt), without setting `modal_open = true` so
        // non-occluded Kitty sidebar icons stay visible while the menu is open.
        if let Some(menu) = &mut self.context_menu {
            menu.render(frame, area, theme);
        }
        // lazygit_popup floats centered over the viewport without setting
        // `modal_open = true`, so non-occluded sidebar Kitty icons (sitting to
        // the left of `popup.outer_area()`) remain visible while occluded ones
        // are stripped cleanly.
        if let Some(popup) = &mut self.lazygit_popup {
            popup.render(frame, area, theme);
        }
        if modal_open {
            self.agent_icon_slots.clear();
        } else {
            if let Some(menu) = &self.context_menu {
                self.agent_icon_slots
                    .retain(|slot| !slot_intersects_context_menu(slot, menu));
            }
            if let Some(popup) = &self.lazygit_popup {
                let popup_rect = popup.outer_area();
                self.agent_icon_slots
                    .retain(|slot| !slot_intersects_rect(slot, popup_rect));
            }
        }
    }

    /// Dock the diagnostics strip under the session-list column: carve
    /// `DIAGNOSTICS_STRIP_HEIGHT` rows off the bottom of `column`, render the
    /// strip there, and return the reduced rect for the list. Returns `column`
    /// unchanged when the strip is hidden or the column is too short to spare
    /// the rows, so the list is never starved below one row.
    fn diagnostics_dock(&mut self, frame: &mut Frame, column: Rect, theme: &Theme) -> Rect {
        self.diagnostics_area = Rect::default();
        if !self.show_diagnostics || column.height <= DIAGNOSTICS_STRIP_HEIGHT {
            return column;
        }
        let rows = Layout::default()
            .direction(Direction::Vertical)
            .constraints([
                Constraint::Min(1),
                Constraint::Length(DIAGNOSTICS_STRIP_HEIGHT),
            ])
            .split(column);
        crate::tui::components::diagnostics::render(
            frame,
            rows[1],
            theme,
            &self.metrics,
            self.diagnostics_hovered,
        );
        self.diagnostics_area = rows[1];
        rows[0]
    }

    fn active_diff_area(&self, area: Rect) -> Rect {
        let Some(diff) = &self.diff_view else {
            return Rect::default();
        };

        let layout = Layout::default()
            .direction(Direction::Vertical)
            .constraints([
                Constraint::Length(3),
                Constraint::Min(10),
                Constraint::Length(3),
            ])
            .split(area);
        let content_area = layout[1];
        let effective_file_list_width = diff
            .file_list_width
            .min(content_area.width.saturating_sub(40))
            .max(5);
        let panes = Layout::default()
            .direction(Direction::Horizontal)
            .constraints([
                Constraint::Length(effective_file_list_width),
                Constraint::Min(40),
            ])
            .split(content_area);
        Block::default().borders(Borders::ALL).inner(panes[1])
    }

    /// Render the collapsed sidebar: a narrow bordered strip standing in
    /// for the full list. The whole strip is the click target (stored in
    /// `expand_strip_area`) and re-expands the sidebar. A `»` glyph hints
    /// the expand direction; the session count sits below it so the strip
    /// still conveys "there are N sessions here".
    fn render_collapsed_strip(&mut self, frame: &mut Frame, area: Rect, theme: &Theme) {
        self.expand_strip_area = area;
        let border_color = match self.view_mode {
            ViewMode::Structured => theme.border,
            ViewMode::Terminal | ViewMode::Tool(_) => theme.terminal_border,
        };
        let sidebar_bg = theme.sidebar_bg();
        // Drop the right border so the preview's left border is the single
        // shared seam, matching the expanded list and DESIGN.md's
        // "eliminate the double-border between list and preview" rule.
        let block = Block::default()
            .borders(Borders::TOP | Borders::LEFT | Borders::BOTTOM)
            .border_type(BorderType::Rounded)
            .border_style(Style::default().fg(border_color))
            .style(Style::default().bg(sidebar_bg));
        let inner = block.inner(area);
        frame.render_widget(block, area);
        if inner.width == 0 || inner.height == 0 {
            return;
        }
        let mut lines = vec![
            Line::from(Span::styled(
                "\u{00BB}",
                Style::default().fg(theme.hint).bg(sidebar_bg).bold(),
            )),
            Line::from(""),
        ];
        // Session count stacked one digit per row, since the strip is a
        // single cell wide.
        for ch in self.instances().len().to_string().chars() {
            lines.push(Line::from(Span::styled(
                ch.to_string(),
                Style::default().fg(theme.dimmed).bg(sidebar_bg),
            )));
        }
        frame.render_widget(
            Paragraph::new(lines)
                .alignment(Alignment::Center)
                .style(Style::default().bg(sidebar_bg)),
            inner,
        );
    }

    fn render_list(&mut self, frame: &mut Frame, area: Rect, theme: &Theme, layout: PaneLayout) {
        self.list_area = area;
        let sidebar_bg = theme.sidebar_bg();
        let list_focused = self.live_send.is_none();
        let normal_focus_color = match self.view_mode {
            ViewMode::Structured => theme.accent,
            ViewMode::Terminal | ViewMode::Tool(_) => theme.terminal_border,
        };
        let focus_color = normal_focus_color;
        let profile = self.active_profile_display();
        let title = match &self.view_mode {
            ViewMode::Structured => {
                compose_list_title("gato", profile, self.group_by, self.sort_order)
            }
            ViewMode::Terminal => {
                compose_list_title("Terminals", profile, self.group_by, self.sort_order)
            }
            ViewMode::Tool(name) => compose_list_title(
                &format!("Tool: {}", name),
                profile,
                self.group_by,
                self.sort_order,
            ),
        };
        let (border_color, title_color) = if list_focused {
            // The selected floating card glows with the accent outline.
            (focus_color, focus_color)
        } else {
            // Keep the unfocused floating card subtly framed in chrome_border
            // so both rounded cards stay crisp while live-send owns focus.
            (theme.chrome_border(), theme.dimmed)
        };
        // The preview's LEFT border is the shared vertical seam in side-by-side,
        // so the list never draws RIGHT (no double line). Focus is communicated
        // through color only, so the border structure never shifts.
        let borders = layout.list_borders();
        // The Trash / Archived sections render in a pinned bottom shelf rather
        // than scrolling with the workspace list. They are a contiguous suffix
        // of `flat_items`; `list_len` is where that suffix begins. A divider
        // sits between the list and the shelf, and when it's shown the sort
        // indicator moves onto it (matching the user-facing mock), so the
        // bottom-border copy is suppressed to avoid showing it twice.
        let shelf_start = self.shelf_start();
        let list_len = shelf_start.unwrap_or(self.flat_items.len());
        let show_divider = shelf_start.is_some() && list_len > 0;
        // Sort indicator rides `title_bottom`; ratatui only renders it when the
        // BOTTOM border exists, so it yields in stacked mode (still reachable via `s`).
        let mut block = Block::default()
            .borders(borders)
            .border_type(BorderType::Rounded)
            .border_style(Style::default().fg(border_color))
            .style(Style::default().bg(sidebar_bg))
            .title(title)
            .title_style(Style::default().fg(title_color).bold())
            .padding(Padding::horizontal(1));
        if borders.contains(Borders::BOTTOM) && !show_divider {
            let label_color = if list_focused {
                theme.secondary_text()
            } else {
                theme.dimmed
            };
            block = block.title_bottom(
                Line::from(vec![
                    Span::styled(" sort: ", Style::default().fg(theme.dimmed)),
                    Span::styled(
                        format!("{} ", self.sort_order.label()),
                        Style::default().fg(label_color),
                    ),
                ])
                .right_aligned(),
            );
        }

        let inner = block.inner(area);
        self.list_inner_area = inner;
        // Zeroed by default; the shelf branch below sets it when a shelf is
        // drawn, so the early-return paths (collapsed strip, empty list) leave
        // no stale rect that could resolve a click to an undrawn shelf row.
        self.shelf_inner_area = Rect::default();
        frame.render_widget(block, area);

        // Collapse affordance on the top-right border. Clicking it shrinks
        // the list to the click-to-expand strip. Drawn as an overlay on the
        // border (after the block) so its clickable rect is known exactly,
        // and skipped on a list too narrow to spare the columns without
        // colliding with the title (`render` already zeroed the rect, so the
        // narrow case needs no else).
        const COLLAPSE_LABEL: &str = " \u{00AB} ";
        const COLLAPSE_LABEL_WIDTH: u16 = 3;
        // Columns kept clear for the title that shares this top border row, so
        // the collapse affordance only draws when it won't collide with it.
        const COLLAPSE_LABEL_TITLE_RESERVE: u16 = 6;
        let right_corner_inset = u16::from(borders.contains(Borders::RIGHT));
        if !self.sidebar_collapsed
            && area.width > COLLAPSE_LABEL_WIDTH + COLLAPSE_LABEL_TITLE_RESERVE + right_corner_inset
        {
            let btn_rect = Rect {
                x: area.right() - right_corner_inset - COLLAPSE_LABEL_WIDTH,
                y: area.y,
                width: COLLAPSE_LABEL_WIDTH,
                height: 1,
            };
            self.collapse_button_area = btn_rect;
            frame.render_widget(
                Paragraph::new(Span::styled(
                    COLLAPSE_LABEL,
                    Style::default().fg(theme.hint).bold(),
                )),
                btn_rect,
            );
        }

        if !self.has_instances() && !self.has_any_groups() {
            self.list_row_to_item.clear();
            self.shelf_row_to_item.clear();
            let empty_text = vec![
                Line::from(Span::styled(
                    "gato",
                    Style::default().fg(theme.title).bold(),
                )),
                Line::from(Span::styled(
                    "───────",
                    Style::default().fg(theme.chrome_border()),
                )),
                Line::from(""),
                Line::from(Span::styled(
                    "No sessions yet",
                    Style::default().fg(theme.secondary_text()),
                )),
                Line::from(""),
                Line::from(vec![
                    Span::styled("Press ", Style::default().fg(theme.dimmed)),
                    Span::styled("n", Style::default().fg(theme.help_key).bold()),
                    Span::styled(" to create one", Style::default().fg(theme.dimmed)),
                ]),
                Line::from(vec![
                    Span::styled("or ", Style::default().fg(theme.dimmed)),
                    Span::styled("gato add .", Style::default().fg(theme.hint)),
                ]),
            ];
            let target = centered_placeholder_area(inner, empty_text.len());
            let para = Paragraph::new(empty_text).alignment(Alignment::Center);
            frame.render_widget(para, target);
            return;
        }

        // Split the inner area into the scrolling workspace list, an optional
        // divider carrying the sort indicator, and the pinned bottom shelf that
        // holds the Trash / Archived sections. With no shelf this reduces to the
        // list filling `inner`, identical to the pre-shelf layout.
        const SHELF_MIN_ROWS: usize = 2;
        let inner_h = inner.height as usize;
        let (list_region, divider_y, shelf_region) = if shelf_start.is_some() {
            let shelf_len = self.flat_items.len() - list_len;
            let divider_rows = if show_divider { 1 } else { 0 };
            // Keep the shelf near 40% of the pane at most so an expanded Trash
            // can't crowd out the workspace list, but always leave room for the
            // two section headers.
            let shelf_cap = ((inner_h * 2) / 5).max(SHELF_MIN_ROWS);
            let shelf_budget = inner_h.saturating_sub(divider_rows);
            let shelf_visible = shelf_len.min(shelf_cap).min(shelf_budget);
            let list_h = inner_h.saturating_sub(shelf_visible + divider_rows);
            let list_region = Rect {
                x: inner.x,
                y: inner.y,
                width: inner.width,
                height: list_h as u16,
            };
            let divider_y = show_divider.then_some(inner.y + list_h as u16);
            let shelf_region = Rect {
                x: inner.x,
                y: inner.y + (list_h + divider_rows) as u16,
                width: inner.width,
                height: shelf_visible as u16,
            };
            (list_region, divider_y, shelf_region)
        } else {
            (inner, None, Rect::default())
        };
        self.list_inner_area = list_region;
        self.shelf_inner_area = shelf_region;

        // --- Workspace list (every row before the shelf) ---
        // Sessions render as spacious 2-line cards (title + flush-right status
        // on row 1, muted branch + age directly underneath on row 2); group
        // headers remain crisp 1-line dividers.
        let list_visible_height = if self.search_bar_visible() {
            (list_region.height as usize).saturating_sub(1)
        } else {
            list_region.height as usize
        };
        let (scroll_start, scroll_end, has_more_above, has_more_below) =
            if self.list_scroll_detached || (shelf_start.is_some() && self.cursor >= list_len) {
                // Keep the workspace viewport anchored where it sits while the
                // user is inspecting the pinned shelf or wheel-scrolling the
                // sidebar independently of the live-send target.
                fit_card_window_from(
                    &self.flat_items[..list_len],
                    self.list_scroll_offset,
                    list_visible_height,
                )
            } else {
                compute_card_scroll(
                    &self.flat_items[..list_len],
                    self.cursor,
                    self.list_scroll_offset,
                    list_visible_height,
                )
            };
        self.list_scroll_offset = scroll_start;

        // Populate BOTH the workspace and shelf visual-row maps in place BEFORE
        // computing `hover_idx` so hovering either line of a 2-line session card
        // or a pinned shelf row resolves to that exact item on the very same
        // frame without per-frame Vec reallocations.
        let max_body_rows = list_visible_height.saturating_sub(usize::from(has_more_below));
        self.list_row_to_item.clear();
        if has_more_above {
            self.list_row_to_item.push(None);
        }
        for (i, item) in self.flat_items[scroll_start..scroll_end].iter().enumerate() {
            let abs_idx = scroll_start + i;
            let h = sidebar_item_height(item);
            for _ in 0..h {
                if self.list_row_to_item.len() < max_body_rows {
                    self.list_row_to_item.push(Some(abs_idx));
                }
            }
        }
        if has_more_below {
            self.list_row_to_item.push(None);
        }

        self.shelf_row_to_item.clear();
        let shelf_scroll = if shelf_start.is_some() && shelf_region.height > 0 {
            let shelf_len = self.flat_items.len().saturating_sub(list_len);
            let shelf_visible = shelf_region.height as usize;
            let sscroll = if self.cursor >= list_len {
                compute_sticky_shelf_scroll(
                    shelf_len,
                    self.cursor - list_len,
                    self.shelf_scroll_offset,
                    shelf_visible,
                )
            } else {
                fit_shelf_window_from(shelf_len, self.shelf_scroll_offset, shelf_visible)
            };
            self.shelf_scroll_offset = sscroll.scroll_offset;
            if sscroll.has_more_above {
                self.shelf_row_to_item.push(None);
            }
            for i in 0..sscroll.list_visible {
                self.shelf_row_to_item
                    .push(Some(list_len + sscroll.scroll_offset + i));
            }
            if sscroll.has_more_below {
                self.shelf_row_to_item.push(None);
            }
            Some(sscroll)
        } else {
            None
        };

        let hover_idx = self.hovered_index();

        let now_ms = now_epoch_ms();
        let now_utc = Utc::now();
        let show_favorite =
            self.sort_order == SortOrder::Attention || crate::session::favorites_first();
        let unread_enabled = crate::session::unread_enabled();

        let mut lines: Vec<Line> = Vec::with_capacity(list_visible_height);
        // Reuse the `agent_icon_slots` backing buffer across frames.
        let mut icon_slots = std::mem::take(&mut self.agent_icon_slots);
        icon_slots.clear();
        // At most one selected item (<=2 rows) and one hovered item (<=2 rows).
        let mut gutter_marks = [(0u16, false); 4];
        let mut gutter_mark_len = 0usize;
        if has_more_above {
            lines.push(Line::from(Span::styled(
                format!("  [{} more above]", scroll_start),
                Style::default().fg(theme.dimmed).italic(),
            )));
        }
        let sidebar_sliding = self.is_sidebar_sliding();
        for (i, item) in self.flat_items[scroll_start..scroll_end].iter().enumerate() {
            let abs_idx = scroll_start + i;
            let is_selected = abs_idx == self.cursor;
            let is_hovered = !is_selected && Some(abs_idx) == hover_idx;
            let is_match =
                !self.search_matches.is_empty() && self.search_matches.contains(&abs_idx);
            let (mut primary, secondary) = self.render_card_lines(
                item,
                is_selected,
                is_match,
                theme,
                inner.width,
                now_ms,
                now_utc,
                show_favorite,
                unread_enabled,
            );

            if lines.len() < max_body_rows {
                if is_selected || is_hovered {
                    let pad = (inner.width as usize).saturating_sub(primary.width());
                    if pad > 0 {
                        primary.spans.push(Span::raw(spaces_cow(pad)));
                    }
                    let bg = if is_selected {
                        theme.session_selection
                    } else {
                        theme.selection
                    };
                    primary = primary.style(Style::default().bg(bg));
                    let row_y = list_region.y.saturating_add(lines.len() as u16);
                    if row_y < list_region.bottom() && gutter_mark_len < gutter_marks.len() {
                        gutter_marks[gutter_mark_len] = (row_y, is_selected);
                        gutter_mark_len += 1;
                    }
                }
                if !sidebar_sliding {
                    if let Some(slot) = self.build_agent_icon_slot(
                        item,
                        &primary,
                        list_region,
                        lines.len(),
                        is_selected,
                        is_hovered,
                    ) {
                        icon_slots.push(slot);
                    }
                }
                lines.push(primary);
            }
            if let Some(mut sub) = secondary {
                if lines.len() < max_body_rows {
                    if is_selected || is_hovered {
                        let pad = (inner.width as usize).saturating_sub(sub.width());
                        if pad > 0 {
                            sub.spans.push(Span::raw(spaces_cow(pad)));
                        }
                        let bg = if is_selected {
                            theme.session_selection
                        } else {
                            theme.selection
                        };
                        sub = sub.style(Style::default().bg(bg));
                        let row_y = list_region.y.saturating_add(lines.len() as u16);
                        if row_y < list_region.bottom() && gutter_mark_len < gutter_marks.len() {
                            gutter_marks[gutter_mark_len] = (row_y, is_selected);
                            gutter_mark_len += 1;
                        }
                    }
                    lines.push(sub);
                }
            }
        }
        if has_more_below {
            let remaining = list_len.saturating_sub(scroll_end);
            lines.push(Line::from(Span::styled(
                format!("  [{} more below]", remaining),
                Style::default().fg(theme.dimmed).italic(),
            )));
        }
        frame.render_widget(Paragraph::new(lines), list_region);

        // --- Divider between the workspace list and pinned shelf ---
        if let Some(dy) = divider_y {
            let divider = Line::from(Span::styled(
                divider_cow(list_region.width as usize),
                Style::default().fg(theme.chrome_border()),
            ));
            frame.render_widget(
                Paragraph::new(divider),
                Rect {
                    x: list_region.x,
                    y: dy,
                    width: list_region.width,
                    height: 1,
                },
            );
        }

        // --- Pinned shelf (Trash / Archived sections), scrolled on its own ---
        if let Some(sscroll) = shelf_scroll {
            let shelf_items = &self.flat_items[list_len..];
            let mut slines: Vec<Line> = Vec::with_capacity(shelf_region.height as usize);
            if sscroll.has_more_above {
                slines.push(Line::from(Span::styled(
                    format!("  [{} more above]", sscroll.scroll_offset),
                    Style::default().fg(theme.dimmed).italic(),
                )));
            }
            for (i, item) in shelf_items
                .iter()
                .skip(sscroll.scroll_offset)
                .take(sscroll.list_visible)
                .enumerate()
            {
                let abs_idx = list_len + sscroll.scroll_offset + i;
                let is_selected = abs_idx == self.cursor;
                let is_hovered = !is_selected && Some(abs_idx) == hover_idx;
                let is_match =
                    !self.search_matches.is_empty() && self.search_matches.contains(&abs_idx);
                let mut line =
                    self.render_item_line(item, is_selected, is_match, theme, inner.width);
                if is_selected || is_hovered {
                    let pad = (inner.width as usize).saturating_sub(line.width());
                    if pad > 0 {
                        line.spans.push(Span::raw(spaces_cow(pad)));
                    }
                    let bg = if is_selected {
                        theme.session_selection
                    } else {
                        theme.selection
                    };
                    line = line.style(Style::default().bg(bg));
                    let row_y = shelf_region.y.saturating_add(slines.len() as u16);
                    if row_y < shelf_region.bottom() && gutter_mark_len < gutter_marks.len() {
                        gutter_marks[gutter_mark_len] = (row_y, is_selected);
                        gutter_mark_len += 1;
                    }
                }
                if !sidebar_sliding {
                    if let Some(slot) = self.build_agent_icon_slot(
                        item,
                        &line,
                        shelf_region,
                        slines.len(),
                        is_selected,
                        is_hovered,
                    ) {
                        icon_slots.push(slot);
                    }
                }
                slines.push(line);
            }
            if sscroll.has_more_below {
                let remaining = shelf_items.len() - sscroll.scroll_offset - sscroll.list_visible;
                slines.push(Line::from(Span::styled(
                    format!("  [{} more below]", remaining),
                    Style::default().fg(theme.dimmed).italic(),
                )));
            }
            frame.render_widget(Paragraph::new(slines), shelf_region);
        }

        // Paint a crisp 1-cell accent indicator in the left padding gutter
        // (`inner.x - 1`, strictly between the outer border and the row text)
        // for the selected / hovered row without shifting any column layout.
        if inner.x > area.x + 1 && gutter_mark_len > 0 {
            let gutter_x = inner.x - 1;
            let selected_gutter_fg = if list_focused {
                theme.accent
            } else {
                theme.accent_muted()
            };
            let buf = frame.buffer_mut();
            let buf_area = buf.area;
            for &(row_y, is_sel) in &gutter_marks[..gutter_mark_len] {
                if buf_area.contains(Position::from((gutter_x, row_y))) {
                    let cell = &mut buf[(gutter_x, row_y)];
                    if is_sel {
                        cell.set_symbol("▎")
                            .set_fg(selected_gutter_fg)
                            .set_bg(sidebar_bg);
                    } else {
                        cell.set_symbol("▏").set_fg(theme.border).set_bg(sidebar_bg);
                    }
                }
            }
        }

        self.agent_icon_slots = icon_slots;

        // Render the search bar while typing AND while a committed search is
        // live, so the query you searched for stays pinned at the bottom of the
        // list until you Esc out. The inverted cursor cell and the terminal
        // caret are only drawn while actively typing; a committed bar is static.
        if self.search_bar_visible() {
            let search_area = Rect {
                x: list_region.x,
                y: list_region.y + list_region.height.saturating_sub(1),
                width: list_region.width,
                height: 1,
            };

            let value = self.search_query.value();
            let text_style = Style::default().fg(theme.search);

            let mut spans = vec![Span::styled("/", text_style)];
            if self.search_active {
                // Split value into: before cursor, char at cursor, after cursor
                // and invert the cursor cell so the caret is visible.
                let cursor_pos = self.search_query.cursor();
                let cursor_style = Style::default().fg(theme.background).bg(theme.search);
                let before: String = value.chars().take(cursor_pos).collect();
                let cursor_char: String = value
                    .chars()
                    .nth(cursor_pos)
                    .map(|c| c.to_string())
                    .unwrap_or_else(|| " ".to_string());
                let after: String = value.chars().skip(cursor_pos + 1).collect();
                if !before.is_empty() {
                    spans.push(Span::styled(before, text_style));
                }
                spans.push(Span::styled(cursor_char, cursor_style));
                if !after.is_empty() {
                    spans.push(Span::styled(after, text_style));
                }
            } else if !value.is_empty() {
                // Committed: the query is static, no caret.
                spans.push(Span::styled(value.to_string(), text_style));
            }

            if !self.search_matches.is_empty() {
                let count_text = format!(
                    " [{}/{}]",
                    self.search_match_index + 1,
                    self.search_matches.len()
                );
                spans.push(Span::styled(count_text, Style::default().fg(theme.dimmed)));
            } else if !value.is_empty() {
                spans.push(Span::styled(" [0/0]", Style::default().fg(theme.dimmed)));
            }

            frame.render_widget(Paragraph::new(Line::from(spans)), search_area);
            if self.search_active && !self.has_overlay_above_search() {
                set_prefixed_input_cursor_position(frame, search_area, "/", &self.search_query);
            }
        }
    }

    fn build_agent_icon_slot(
        &self,
        item: &Item,
        line: &Line<'_>,
        region: Rect,
        row_offset: usize,
        is_selected: bool,
        is_hovered: bool,
    ) -> Option<crate::tui::agent_icons::AgentIconSlot> {
        if !self.kitty_icons_enabled || line.spans.is_empty() {
            return None;
        }
        let (icon_id, prefix_cols) = match item {
            Item::Session { id, .. } => {
                if self.view_mode != ViewMode::Structured {
                    return None;
                }
                let inst = self.get_instance(id)?;
                let icon_id = crate::tui::agent_icons::icon_id_for_tool(&inst.tool)?;
                // In 2-line session cards, span[0] is the indent and span[1] is the
                // 3-cell logo placeholder (`"   "`), while compact shelf rows put the
                // status glyph in span[1] and the placeholder in span[2]. Match the
                // placeholder span directly so both layouts place the logo cleanly.
                let cols = if line.spans.get(1).is_some_and(|s| s.content == "   ") {
                    line.spans[0].width() as u16
                } else if line.spans.get(2).is_some_and(|s| s.content == "   ") {
                    (line.spans[0].width() + line.spans[1].width()) as u16
                } else {
                    return None;
                };
                (icon_id, cols)
            }
            Item::Group { path, .. } => {
                let icon_id = crate::tui::agent_icons::icon_id_for_section_path(path)?;
                // Section headers put indent in span[0], chevron in span[1], `" "` in
                // span[2], and the 3-cell Kitty icon placeholder (`"   "`) in span[3].
                if !line.spans.get(3).is_some_and(|s| s.content == "   ") {
                    return None;
                }
                let cols =
                    (line.spans[0].width() + line.spans[1].width() + line.spans[2].width()) as u16;
                (icon_id, cols)
            }
        };
        let x = region.x.saturating_add(prefix_cols);
        let y = region.y.saturating_add(row_offset as u16);
        let icon_cols = crate::tui::agent_icons::KITTY_ICON_COLS as u16;
        if x.saturating_add(icon_cols) <= region.right() && y < region.bottom() {
            let highlight = if is_selected {
                2
            } else if is_hovered {
                1
            } else {
                0
            };
            Some(crate::tui::agent_icons::AgentIconSlot {
                x,
                y,
                icon_id,
                highlight,
            })
        } else {
            None
        }
    }

    fn has_overlay_above_search(&self) -> bool {
        #[cfg(feature = "serve")]
        let serve_open = self.serve_view.is_some();
        #[cfg(not(feature = "serve"))]
        let serve_open = false;

        self.show_help
            || self.new_dialog.is_some()
            || self.confirm_dialog.is_some()
            || self.unified_delete_dialog.is_some()
            || self.group_delete_options_dialog.is_some()
            || self.rename_dialog.is_some()
            || self.worktree_name_dialog.is_some()
            || self.repo_trust_dialog.is_some()
            || self.hooks_install_dialog.is_some()
            || self.volume_ignores_glob_dialog.is_some()
            || self.intro_dialog.is_some()
            || self.no_agents_dialog.is_some()
            || self.changelog_dialog.is_some()
            || self.telemetry_consent_dialog.is_some()
            || self.tips_dialog.is_some()
            || self.info_dialog.is_some()
            || self.profile_picker_dialog.is_some()
            || self.group_picker_dialog.is_some()
            || self.sort_picker_dialog.is_some()
            || self.attach_project_dialog.is_some()
            || self.project_session_picker_dialog.is_some()
            || self.projects_dialog.is_some()
            || self.plugin_manager_dialog.is_some()
            || self.skills_manager_dialog.is_some()
            || self.command_palette.is_some()
            || self.send_message_dialog.is_some()
            || self.agent_chat_dialog.is_some()
            || self.ask_agent_dialog.is_some()
            || self.update_confirm_dialog.is_some()
            || serve_open
    }

    pub(super) fn render_item_line(
        &self,
        item: &Item,
        is_selected: bool,
        is_match: bool,
        theme: &Theme,
        list_width: u16,
    ) -> Line<'static> {
        let indent = get_indent(item.depth());

        // Attention-mode-gated visuals. Favorite, snooze (decoration), and
        // urgent only render when the user is in Attention sort, so the
        // sidebar stays clean for users who don't run a high-volume
        // triage workflow. Archive stays universal because it's a
        // lifecycle action (the pane is killed), and its rows live in
        // the dedicated bottom-pinned "Archived" section regardless of
        // sort mode.
        let in_attention = self.sort_order == SortOrder::Attention;
        // Favorite is a pin in every sort order once favorites-first is on, so
        // its decoration follows the same predicate as the keybinding
        // (`Context::FavoritesUsable`). Snooze and urgent stay Attention-only:
        // both are tied to the tier model, which only exists there.
        let show_favorite = in_attention || crate::session::favorites_first();

        use std::borrow::Cow;

        if let Item::Group {
            path,
            name,
            collapsed,
            session_count,
            archived_at,
            ..
        } = item
        {
            // Mark pinned project headers with a trailing pin glyph so an
            // empty (sessionless) pinned project still reads as deliberate
            // rather than stale. Project view only; the registry lookup is
            // keyed by the header label.
            let pinned = self.group_by == GroupByMode::Project
                && !crate::session::is_synthetic_project_header(path)
                && self.is_project_label_pinned(name);
            // The top-level shelf section headers get a leading type glyph
            // so they read as system shelves, not user groups. Project
            // sub-folders nested under Archived keep the plain label.
            let section_glyph = if crate::session::is_trash_section_path(path) {
                Some(ICON_TRASH_SECTION)
            } else if crate::session::is_archived_section_path(path) {
                Some(ICON_ARCHIVED_SECTION)
            } else if crate::session::is_inactive_section_path(path) {
                Some(ICON_INACTIVE_SECTION)
            } else {
                None
            };
            let archived_mod = |s: Style| {
                if archived_at.is_some() {
                    s.add_modifier(Modifier::ITALIC).add_modifier(Modifier::DIM)
                } else {
                    s
                }
            };
            let sel_mod = |s: Style| {
                if is_selected {
                    selected_row_style(s, theme)
                } else {
                    s
                }
            };
            let mut chevron_style = sel_mod(archived_mod(Style::default().fg(theme.hint)));
            let mut name_style = sel_mod(archived_mod(Style::default().fg(theme.group).bold()));
            let count_style = sel_mod(archived_mod(Style::default().fg(theme.dimmed)));
            let pin_style = sel_mod(archived_mod(Style::default().fg(theme.help_key)));
            if is_match {
                chevron_style = chevron_style.add_modifier(Modifier::BOLD);
                name_style = name_style.add_modifier(Modifier::BOLD);
            }
            let icon = if *collapsed {
                ICON_COLLAPSED
            } else {
                ICON_EXPANDED
            };
            let mut group_spans = Vec::with_capacity(9);
            group_spans.push(Span::raw(indent));
            group_spans.push(Span::styled(icon, chevron_style));
            group_spans.push(Span::raw(" "));
            if self.kitty_icons_enabled
                && crate::tui::agent_icons::icon_id_for_section_path(path).is_some()
            {
                group_spans.push(Span::raw("   "));
            } else if let Some(glyph) = section_glyph {
                group_spans.push(Span::styled(glyph, chevron_style));
                group_spans.push(Span::raw(" "));
            }
            group_spans.push(Span::styled(name.clone(), name_style));
            group_spans.push(Span::styled(format!(" ({})", session_count), count_style));
            if pinned && section_glyph.is_none() {
                group_spans.push(Span::raw(" "));
                group_spans.push(Span::styled(ICON_PINNED, pin_style));
            }
            // Subtle dotted ink hairline filling the remaining header width
            // (`┄` U+2504 never collides with `─` box-border seam tests).
            let used_w: usize = group_spans.iter().map(|s| s.width()).sum();
            let avail = (list_width as usize).saturating_sub(used_w.saturating_add(2));
            if avail >= 3 && !is_selected {
                let rule_style = archived_mod(Style::default().fg(theme.chrome_border()));
                group_spans.push(Span::raw(" "));
                group_spans.push(Span::styled(hairline_cow(avail), rule_style));
            }
            return Line::from(group_spans);
        }

        let (icon, text, style): (&str, Cow<str>, Style) = match item {
            Item::Group { .. } => unreachable!(),
            Item::Session { id, .. } => {
                if let Some(inst) = self.get_instance(id) {
                    match self.view_mode {
                        ViewMode::Structured => {
                            // For Idle sessions, decay color from `fresh_idle`
                            // toward `idle` over `idle_decay_window`. A slow
                            // `breathe` rattle replaces the static braille
                            // glyph while we're inside the window, matching
                            // the animated visual language of the other
                            // attention-worthy states (Running, Waiting,
                            // Starting). Also serves as a redundant cue for
                            // colorblind users / monochrome terminals.
                            //
                            // Archive/snooze then overrides the live spinner.
                            // A shelved session's underlying status is noise;
                            // an animated row reads as "still alive" and pulls
                            // the eye away from real attention items.
                            let idle_age = inst.idle_age();
                            let is_fresh_idle =
                                matches!(idle_age, Some(age) if age < self.idle_decay_window);
                            // Dormant (idle-reaped, resumable) structured
                            // workers get their own glyph + dim amber, taking
                            // precedence over the raw status. Unread still
                            // wins over dormancy below (an unseen finished turn
                            // is the more actionable signal, matching the web
                            // sidebar's unread-dot precedence). See #2250.
                            let is_shown_dormant = inst.is_shown_dormant();
                            let mut icon = if is_shown_dormant {
                                ICON_DORMANT
                            } else {
                                match inst.status {
                                    Status::Running => spinner_running(&inst.created_at),
                                    Status::Waiting => spinner_waiting(&inst.created_at),
                                    Status::Idle if is_fresh_idle => {
                                        spinner_idle_fresh(&inst.created_at, inst.idle_entered_at)
                                    }
                                    Status::Idle => ICON_IDLE,
                                    Status::Unknown => ICON_UNKNOWN,
                                    Status::Stopped => ICON_STOPPED,
                                    Status::Error => ICON_ERROR,
                                    Status::Starting => spinner_starting(&inst.created_at),
                                    Status::Deleting => ICON_DELETING,
                                    Status::Creating => spinner_starting(&inst.created_at),
                                }
                            };
                            // Unread paints only on resting rows
                            // (Idle/Unknown): a live status (Running/Waiting/
                            // Starting/...) supersedes it and keeps its own
                            // color AND spinner. Auto-unread only ever lands
                            // on Idle; a manual flag on a live row defers to
                            // the live state. Archived/snoozed/urgent below
                            // still override on top.
                            // Sunk rows (archived/snoozed) never paint unread:
                            // the user dismissed the row, so surfacing it as
                            // unread contradicts that. The flag stays on disk,
                            // so unarchiving/unsnoozing restores it. Snooze is
                            // checked in every sort mode here (unlike the
                            // Attention-only snooze decoration below), so a
                            // snoozed unread row outside Attention sort still
                            // drops the dot (#2571).
                            let unread_resting = crate::session::unread_enabled()
                                && inst.is_unread()
                                && !inst.is_archived()
                                && !inst.is_snoozed()
                                && matches!(inst.status, Status::Idle | Status::Unknown);
                            let color = if is_shown_dormant && !unread_resting {
                                theme.dormant()
                            } else {
                                match inst.status {
                                    Status::Running => theme.running,
                                    Status::Waiting => theme.waiting,
                                    Status::Idle if unread_resting => theme.unread,
                                    Status::Idle => {
                                        theme.idle_color_at_age(idle_age, self.idle_decay_window)
                                    }
                                    Status::Unknown if unread_resting => theme.unread,
                                    Status::Unknown => theme.waiting,
                                    Status::Stopped => theme.dimmed,
                                    Status::Error => theme.error,
                                    Status::Starting => theme.dimmed,
                                    Status::Deleting => theme.waiting,
                                    Status::Creating => theme.accent,
                                }
                            };
                            let mut style = Style::default().fg(color);
                            if unread_resting {
                                // Make unread unmistakable: a solid dot glyph
                                // plus bold, on top of the `theme.unread`
                                // color set above. A plain color swap read as
                                // too subtle (#2088 review). Sink/urgent
                                // states below still override icon + style.
                                icon = ICON_UNREAD;
                                style = style.add_modifier(ratatui::style::Modifier::BOLD);
                            }
                            if (inst.is_archived() || inst.is_trashed())
                                && !matches!(inst.status, Status::Error | Status::Deleting)
                            {
                                // Archived and trashed rows render with one
                                // uniform muted glyph regardless of underlying
                                // pane status. The pane is dead, so painting
                                // the persisted Running/Waiting status
                                // would be misleading. The Archived
                                // section header is the sole textual
                                // cue, so no italic/dim modifier is
                                // applied here; just a dim color. Error and
                                // Deleting are live delete-operation states,
                                // not pane statuses, so they keep their real
                                // glyph and color (see `agent_row_icon`).
                                icon = agent_row_icon(inst);
                                style = Style::default().fg(theme.dimmed);
                            } else if in_attention && inst.is_snoozed() {
                                // Snooze decoration is Attention-only.
                                // Outside Attention the row paints its
                                // real status (the timer keeps running;
                                // the visual treatment just doesn't
                                // surface).
                                icon = agent_row_icon(inst);
                                style = Style::default()
                                    .fg(theme.dimmed)
                                    .add_modifier(ratatui::style::Modifier::ITALIC)
                                    .add_modifier(ratatui::style::Modifier::DIM);
                            } else if in_attention && inst.is_urgent() {
                                // Urgent decoration is Attention-only.
                                // The flag still persists in non-
                                // Attention modes, but the cross-tier
                                // promoter visual only makes sense when
                                // tier ordering is in effect.
                                style = Style::default()
                                    .fg(theme.error)
                                    .add_modifier(ratatui::style::Modifier::BOLD)
                                    .add_modifier(ratatui::style::Modifier::RAPID_BLINK);
                            } else if show_favorite && crate::session::is_live_favorite(inst) {
                                style = style
                                    .add_modifier(ratatui::style::Modifier::BOLD)
                                    .add_modifier(ratatui::style::Modifier::UNDERLINED);
                            }
                            // Prefix priority: archive (no prefix) wins
                            // over snooze (`z `) wins over urgent (`! `)
                            // wins over favorite (`* `). Snooze and urgent
                            // are Attention-mode-only so users in Newest /
                            // AZ / etc. don't see decoration for state they
                            // didn't opt into managing; the favorite star
                            // also shows elsewhere, because favorites-first
                            // pins the row there too.
                            let title_text = if inst.is_archived() || inst.is_trashed() {
                                Cow::Owned(inst.title.clone())
                            } else if in_attention && inst.is_snoozed() {
                                Cow::Owned(format!("z {}", inst.title))
                            } else if in_attention && inst.is_urgent() {
                                Cow::Owned(format!("! {}", inst.title))
                            } else if show_favorite && crate::session::is_live_favorite(inst) {
                                Cow::Owned(format!("* {}", inst.title))
                            } else {
                                Cow::Owned(inst.title.clone())
                            };
                            (icon, title_text, style)
                        }
                        ViewMode::Terminal => {
                            // For sandboxed sessions, check the appropriate terminal based on mode
                            let terminal_mode = if inst.is_sandboxed() {
                                self.get_terminal_mode(id)
                            } else {
                                TerminalMode::Host
                            };
                            let terminal_running = match terminal_mode {
                                TerminalMode::Container => inst
                                    .container_terminal_tmux_session()
                                    .map(|s| s.exists())
                                    .unwrap_or(false),
                                TerminalMode::Host => inst
                                    .terminal_tmux_session()
                                    .map(|s| s.exists())
                                    .unwrap_or(false),
                            };
                            // Unread is an Agent-view concept: it means the agent
                            // produced output the user hasn't looked at. The
                            // paired terminal has no such notion, so Terminal
                            // view never paints the unread dot; the row just
                            // tracks whether its terminal pane is live.
                            let (mut icon, color) = if terminal_running {
                                (spinner_running(&inst.created_at), theme.terminal_active)
                            } else {
                                (ICON_IDLE, theme.dimmed)
                            };
                            let mut style = Style::default().fg(color);
                            if inst.is_archived() || inst.is_trashed() {
                                // Archive/trash lifecycle override mirrors the
                                // Agent-view path: dim color, stopped
                                // icon, no italic/dim modifier; the
                                // Archived section header is the cue.
                                icon = ICON_STOPPED;
                                style = Style::default().fg(theme.dimmed);
                            } else if in_attention && inst.is_snoozed() {
                                icon = ICON_STOPPED;
                                style = Style::default()
                                    .fg(theme.dimmed)
                                    .add_modifier(ratatui::style::Modifier::ITALIC)
                                    .add_modifier(ratatui::style::Modifier::DIM);
                            } else if in_attention && inst.is_urgent() {
                                style = Style::default()
                                    .fg(theme.error)
                                    .add_modifier(ratatui::style::Modifier::BOLD)
                                    .add_modifier(ratatui::style::Modifier::RAPID_BLINK);
                            } else if show_favorite && crate::session::is_live_favorite(inst) {
                                style = style
                                    .add_modifier(ratatui::style::Modifier::BOLD)
                                    .add_modifier(ratatui::style::Modifier::UNDERLINED);
                            }
                            let title_text = if inst.is_archived() || inst.is_trashed() {
                                Cow::Owned(inst.title.clone())
                            } else if in_attention && inst.is_snoozed() {
                                Cow::Owned(format!("z {}", inst.title))
                            } else if in_attention && inst.is_urgent() {
                                Cow::Owned(format!("! {}", inst.title))
                            } else if show_favorite && crate::session::is_live_favorite(inst) {
                                Cow::Owned(format!("* {}", inst.title))
                            } else {
                                Cow::Owned(inst.title.clone())
                            };
                            (icon, title_text, style)
                        }
                        ViewMode::Tool(ref tool_name) => {
                            let tool_session =
                                crate::tmux::ToolSession::new(&inst.id, &inst.title, tool_name);
                            let tool_running =
                                tool_session.exists() && !tool_session.is_pane_dead();
                            let (icon, color) = if tool_running {
                                (spinner_running(&inst.created_at), theme.terminal_active)
                            } else {
                                (ICON_IDLE, theme.dimmed)
                            };
                            let mut style = Style::default().fg(color);
                            let title_text =
                                if show_favorite && crate::session::is_live_favorite(inst) {
                                    style = style
                                        .add_modifier(ratatui::style::Modifier::BOLD)
                                        .add_modifier(ratatui::style::Modifier::UNDERLINED);
                                    Cow::Owned(format!("* {}", inst.title))
                                } else {
                                    Cow::Owned(inst.title.clone())
                                };
                            (icon, title_text, style)
                        }
                    }
                } else {
                    (
                        "?",
                        Cow::Owned(id.clone()),
                        Style::default().fg(theme.dimmed),
                    )
                }
            }
        };

        let mut line_spans = Vec::with_capacity(5);
        line_spans.push(Span::raw(indent));
        // A search match highlights with weight only. Recoloring anything to
        // `theme.search` (a yellow/amber in most themes) collided with the
        // status palette: a running match's spinner turned amber and read as
        // "waiting" even though the status was fine (#3038 follow-up). Bold both
        // the status spinner and the title instead, so neither ever lies about
        // status and the match still stands out.
        let mut icon_style = style.add_modifier(Modifier::BOLD);
        let mut text_style = if is_selected {
            selected_row_style(style, theme)
        } else {
            style
        };
        if is_match {
            icon_style = icon_style.add_modifier(ratatui::style::Modifier::BOLD);
            text_style = text_style.add_modifier(ratatui::style::Modifier::BOLD);
        }
        line_spans.push(Span::styled(format!("{} ", icon), icon_style));
        if let Item::Session { id, .. } = item {
            if self.view_mode == ViewMode::Structured {
                if let Some(inst) = self.get_instance(id) {
                    if self.kitty_icons_enabled
                        && crate::tui::agent_icons::icon_id_for_tool(&inst.tool).is_some()
                    {
                        line_spans.push(Span::raw("   "));
                    } else {
                        let agent_icon = agent_sidebar_badge(&inst.tool);
                        if !agent_icon.is_empty() {
                            let muted = inst.is_archived()
                                || inst.is_trashed()
                                || (in_attention && inst.is_snoozed());
                            let tag_style = agent_badge_style(&inst.tool, muted, theme);
                            line_spans.push(Span::styled(
                                format!("{agent_icon} "),
                                if is_selected {
                                    selected_row_style(tag_style, theme)
                                } else {
                                    tag_style
                                },
                            ));
                        }
                    }
                }
            }
        }
        line_spans.push(Span::styled(text.into_owned(), text_style));

        if let Item::Session { id, .. } = item {
            if let Some(inst) = self.get_instance(id) {
                // Config-driven suffix next to the session title. This owns
                // the branch/profile/sandbox slot, so `None` means no suffix.
                // Counted into `used_width` below so the activity column still
                // right-aligns past the tag.
                if let Some(tag) =
                    compute_row_tag(inst, self.row_tag_mode, self.active_profile.is_none())
                {
                    let tag_style =
                        Style::default().fg(if self.row_tag_mode == RowTagMode::Branch {
                            theme.branch
                        } else {
                            theme.dimmed
                        });
                    line_spans.push(Span::styled(
                        format!("  {}", tag.rendered()),
                        if is_selected {
                            selected_row_style(tag_style, theme)
                        } else {
                            tag_style
                        },
                    ));
                }

                // Right edge of the row: optional terminal-mode badge, and
                // an activity column (last-accessed for non-Idle rows,
                // time-since-stop for Idle rows, snooze remainder for
                // snoozed rows). Both pin to the pane's right edge so the
                // column lines up vertically across the session list.
                //
                // Decision is per-row: show the column only if the prefix
                // (indent + icon + title + branch info) plus the column
                // slot and any badge fits inside `list_width`. On narrow
                // panes a long title would otherwise clip the column or
                // push it off-screen, so we hide the column for that row
                // rather than mangle the title. The badge follows existing
                // behavior (always pushed in Terminal+sandboxed mode).
                //
                // Idle-row note: column drives off `idle_entered_at`, not
                // `last_accessed_at`. The latter is bumped by user
                // interaction (attach, send-keys), which would lie about
                // how long it's actually been since the agent stopped.
                //
                // Acp-mode sessions are web-only (the TUI has no
                // structured rendering surface). Surface this with a
                // [web] badge so the user knows pressing Enter will
                // open an info dialog instead of attaching to a tmux
                // pane that doesn't exist. Takes precedence over the
                // existing container/host badge in Structured view; the
                // Terminal view keeps its existing badging because
                // the host terminal still works against the worktree.
                let used_width: usize = line_spans.iter().map(|s| s.width()).sum();

                let mut is_ssh_badge = false;
                let badge_text: Option<Cow<'static, str>> =
                    if inst.is_structured() && self.view_mode != ViewMode::Terminal {
                        // Renamed from `[web]` now that the TUI renders
                        // structured-view sessions natively; `[structured]`
                        // better describes the view the badge marks.
                        Some(Cow::Borrowed(" [structured]"))
                    } else if self.view_mode == ViewMode::Terminal && inst.is_sandboxed() {
                        Some(Cow::Borrowed(match self.get_terminal_mode(id) {
                            TerminalMode::Container => " [container]",
                            TerminalMode::Host => " [host]",
                        }))
                    } else if inst.is_structured() {
                        // Terminal view, non-sandboxed: the container/host
                        // badge doesn't apply, so keep marking structured
                        // rows; without it Enter opening the structured
                        // view (not a tmux attach) comes as a surprise.
                        Some(Cow::Borrowed(" [structured]"))
                    } else if let Some(host) = inst.ssh_host() {
                        is_ssh_badge = true;
                        let list_w = list_width as usize;
                        // Prefer fitting both the activity column and `[ssh:<host>]`;
                        // on narrower widths fall back to fitting just `[ssh:<host>]`.
                        let with_col_budget = list_w.saturating_sub(
                            used_width + LAST_ACTIVITY_SLOT + LAST_ACTIVITY_RIGHT_MARGIN,
                        );
                        let without_col_budget =
                            list_w.saturating_sub(used_width + LAST_ACTIVITY_RIGHT_MARGIN);
                        format_compact_ssh_badge(host, with_col_budget)
                            .or_else(|| format_compact_ssh_badge(host, without_col_budget))
                            .map(Cow::Owned)
                    } else {
                        None
                    };
                let badge_width = badge_text
                    .as_deref()
                    .map_or(0, unicode_width::UnicodeWidthStr::width);

                let column_pad = activity_column_padding(used_width, list_width, badge_width);
                let column_fits = column_pad.is_some();
                if let Some(pad_len) = column_pad {
                    if pad_len > 0 {
                        line_spans.push(Span::raw(spaces_cow(pad_len)));
                    }
                    // In Attention mode, snoozed rows show remaining sleep
                    // time ("23m" / "1h"). Outside Attention mode, snooze
                    // is invisible (the timer still ticks; we just don't
                    // surface it) so the column falls through to the
                    // normal age path.
                    // Idle rows show time-since-stop (`idle_entered_at`)
                    // since `last_accessed_at` would lie after attach/send.
                    // Fall back to `last_accessed_at` when `idle_entered_at`
                    // is missing.
                    let snooze_remaining = if in_attention {
                        inst.snooze_remaining()
                    } else {
                        None
                    };
                    let age = if let Some(remaining) = snooze_remaining {
                        format_snooze_remaining(remaining)
                    } else {
                        let age_ts = if inst.status == Status::Idle {
                            inst.idle_entered_at.or(inst.last_accessed_at)
                        } else {
                            inst.last_accessed_at
                        };
                        format_relative_age_at(age_ts, Utc::now())
                    };
                    let padded = format!("{:>width$}", age, width = LAST_ACTIVITY_SLOT);
                    let activity_style = Style::default().fg(theme.dimmed);
                    line_spans.push(Span::styled(
                        padded,
                        if is_selected {
                            selected_row_style(activity_style, theme)
                        } else {
                            activity_style
                        },
                    ));
                }

                if let Some(badge) = badge_text {
                    if is_ssh_badge && !column_fits {
                        let right_pad = (list_width as usize)
                            .saturating_sub(used_width + badge_width + LAST_ACTIVITY_RIGHT_MARGIN);
                        if right_pad > 0 {
                            line_spans.push(Span::raw(spaces_cow(right_pad)));
                        }
                    }
                    let badge_color = if is_ssh_badge {
                        theme.accent
                    } else {
                        theme.sandbox
                    };
                    let badge_style = Style::default().fg(badge_color);
                    line_spans.push(Span::styled(
                        badge,
                        if is_selected {
                            selected_row_style(badge_style, theme)
                        } else {
                            badge_style
                        },
                    ));
                }
                if column_fits || (is_ssh_badge && badge_width > 0) {
                    line_spans.push(Span::raw(spaces_cow(LAST_ACTIVITY_RIGHT_MARGIN)));
                }
            }
        }

        Line::from(line_spans)
    }

    /// Render a sidebar workspace item as either a crisp 1-line group header or
    /// a spacious 2-line conversation card:
    /// - Line 1: `[indent][agent logo] [title]` with `[status glyph]` flush right
    /// - Line 2: `[indent + logo offset] [branch / tag · age] [badge]` under title
    #[allow(clippy::too_many_arguments)]
    fn render_card_lines(
        &self,
        item: &Item,
        is_selected: bool,
        is_match: bool,
        theme: &Theme,
        list_width: u16,
        now_ms: u128,
        now_utc: DateTime<Utc>,
        show_favorite: bool,
        unread_enabled: bool,
    ) -> (Line<'static>, Option<Line<'static>>) {
        let Item::Session { id, depth, .. } = item else {
            return (
                self.render_item_line(item, is_selected, is_match, theme, list_width),
                None,
            );
        };
        let Some(inst) = self.get_instance(id) else {
            // Keep exact 2-line height parity with `sidebar_item_height` so
            // `list_row_to_item` never drifts even if an instance vanished
            // mid-frame.
            return (
                self.render_item_line(item, is_selected, is_match, theme, list_width),
                Some(Line::default()),
            );
        };

        let indent = get_indent(*depth);
        let in_attention = self.sort_order == SortOrder::Attention;
        let archived_or_trashed = inst.is_archived() || inst.is_trashed();
        let attention_snoozed = in_attention && inst.is_snoozed();
        let attention_urgent = in_attention && inst.is_urgent();
        let is_fav = show_favorite && crate::session::is_live_favorite(inst);

        let (status_glyph, status_glyph_style, mut title_base_style) = match &self.view_mode {
            ViewMode::Structured => {
                let idle_age = inst.idle_age();
                let is_fresh_idle = matches!(idle_age, Some(age) if age < self.idle_decay_window);
                let is_shown_dormant = inst.is_shown_dormant();
                let unread = unread_enabled
                    && inst.is_unread()
                    && !inst.is_archived()
                    && !inst.is_snoozed()
                    && matches!(inst.status, Status::Idle | Status::Unknown);

                let (mut glyph, mut g_style, mut t_style) = if is_shown_dormant && !unread {
                    let s = Style::default().fg(theme.dormant());
                    (ICON_DORMANT, s.bold(), s)
                } else if unread {
                    let (g, gs) = fancy_unread_indicator_at(&inst.created_at, now_ms, theme);
                    (g, gs, Style::default().fg(theme.unread).bold())
                } else {
                    match inst.status {
                        Status::Running => {
                            let (g, gs) =
                                fancy_running_indicator_at(&inst.created_at, now_ms, theme);
                            (g, gs, Style::default().fg(theme.running))
                        }
                        Status::Waiting => {
                            let (g, gs) =
                                fancy_waiting_indicator_at(&inst.created_at, now_ms, theme);
                            (g, gs, Style::default().fg(theme.waiting))
                        }
                        Status::Idle if is_fresh_idle => {
                            let (g, gs) = fancy_idle_fresh_indicator_at(
                                &inst.created_at,
                                inst.idle_entered_at,
                                idle_age,
                                self.idle_decay_window,
                                now_ms,
                                theme,
                            );
                            let ts = Style::default()
                                .fg(theme.idle_color_at_age(idle_age, self.idle_decay_window));
                            (g, gs, ts)
                        }
                        Status::Idle => {
                            let ts = Style::default()
                                .fg(theme.idle_color_at_age(idle_age, self.idle_decay_window));
                            (ICON_IDLE, ts.bold(), ts)
                        }
                        Status::Unknown => {
                            let ts = Style::default().fg(theme.waiting);
                            (ICON_UNKNOWN, ts.bold(), ts)
                        }
                        Status::Stopped => {
                            let ts = Style::default().fg(theme.dimmed);
                            (ICON_STOPPED, ts.bold(), ts)
                        }
                        Status::Error => {
                            let (g, gs) = fancy_error_indicator_at(&inst.created_at, now_ms, theme);
                            (g, gs, Style::default().fg(theme.error))
                        }
                        Status::Starting | Status::Creating => {
                            let (g, gs) =
                                fancy_starting_indicator_at(&inst.created_at, now_ms, theme);
                            let tc = if inst.status == Status::Creating {
                                theme.accent
                            } else {
                                theme.dimmed
                            };
                            (g, gs, Style::default().fg(tc))
                        }
                        Status::Deleting => {
                            let ts = Style::default().fg(theme.waiting);
                            (ICON_DELETING, ts.bold(), ts)
                        }
                    }
                };
                if archived_or_trashed && !matches!(inst.status, Status::Error | Status::Deleting) {
                    glyph = ICON_STOPPED;
                    g_style = Style::default().fg(theme.dimmed).bold();
                    t_style = Style::default().fg(theme.dimmed);
                } else if attention_snoozed {
                    glyph = "z";
                    g_style = Style::default()
                        .fg(theme.dimmed)
                        .add_modifier(Modifier::ITALIC | Modifier::DIM);
                    t_style = g_style;
                } else if attention_urgent {
                    glyph = "!";
                    g_style = Style::default()
                        .fg(theme.error)
                        .add_modifier(Modifier::BOLD | Modifier::RAPID_BLINK);
                    t_style = g_style;
                }
                (glyph, g_style, t_style)
            }
            ViewMode::Terminal => {
                let terminal_mode = if inst.is_sandboxed() {
                    self.get_terminal_mode(id)
                } else {
                    TerminalMode::Host
                };
                let terminal_running = match terminal_mode {
                    TerminalMode::Container => inst
                        .container_terminal_tmux_session()
                        .map(|s| s.exists())
                        .unwrap_or(false),
                    TerminalMode::Host => inst
                        .terminal_tmux_session()
                        .map(|s| s.exists())
                        .unwrap_or(false),
                };
                let (mut glyph, mut g_style, mut t_style) = if terminal_running {
                    let (g, _) = fancy_running_indicator_at(&inst.created_at, now_ms, theme);
                    let s = Style::default().fg(theme.terminal_active);
                    (g, s.bold(), s)
                } else {
                    let s = Style::default().fg(theme.dimmed);
                    (ICON_IDLE, s.bold(), s)
                };
                if archived_or_trashed {
                    glyph = ICON_STOPPED;
                    g_style = Style::default().fg(theme.dimmed).bold();
                    t_style = Style::default().fg(theme.dimmed);
                } else if attention_snoozed {
                    glyph = "z";
                    g_style = Style::default()
                        .fg(theme.dimmed)
                        .add_modifier(Modifier::ITALIC | Modifier::DIM);
                    t_style = g_style;
                } else if attention_urgent {
                    glyph = "!";
                    g_style = Style::default()
                        .fg(theme.error)
                        .add_modifier(Modifier::BOLD | Modifier::RAPID_BLINK);
                    t_style = g_style;
                }
                (glyph, g_style, t_style)
            }
            ViewMode::Tool(tool_name) => {
                let tool_session = crate::tmux::ToolSession::new(&inst.id, &inst.title, tool_name);
                let tool_running = tool_session.exists() && !tool_session.is_pane_dead();
                if tool_running {
                    let (g, _) = fancy_running_indicator_at(&inst.created_at, now_ms, theme);
                    let s = Style::default().fg(theme.terminal_active);
                    (g, s.bold(), s)
                } else {
                    let s = Style::default().fg(theme.dimmed);
                    (ICON_IDLE, s.bold(), s)
                }
            }
        };
        let mut status_style = status_glyph_style;
        if is_match {
            status_style = status_style.add_modifier(Modifier::BOLD);
            title_base_style = title_base_style.add_modifier(Modifier::BOLD);
        }

        // --- Row 1: [indent][logo] [title] ... [status] ---
        let list_w = list_width as usize;
        let mut row1: Vec<Span<'static>> = Vec::with_capacity(8);
        row1.push(Span::raw(indent));

        let logo_pad_cols: usize;
        if self.view_mode == ViewMode::Structured
            && self.kitty_icons_enabled
            && crate::tui::agent_icons::icon_id_for_tool(&inst.tool).is_some()
        {
            row1.push(Span::raw("   "));
            logo_pad_cols = 3;
        } else if self.view_mode == ViewMode::Structured {
            let badge = agent_sidebar_badge(&inst.tool);
            if !badge.is_empty() {
                let muted = archived_or_trashed || attention_snoozed;
                let tag_style = agent_badge_style(&inst.tool, muted, theme);
                row1.push(Span::styled(
                    badge,
                    if is_selected {
                        selected_row_style(tag_style, theme)
                    } else {
                        tag_style
                    },
                ));
                row1.push(Span::raw(" "));
                logo_pad_cols = 2;
            } else {
                logo_pad_cols = 0;
            }
        } else {
            logo_pad_cols = 0;
        }

        let raw_title: Cow<'_, str> = if archived_or_trashed {
            Cow::Borrowed(inst.title.as_str())
        } else if attention_snoozed {
            Cow::Owned(format!("z {}", inst.title))
        } else if attention_urgent {
            Cow::Owned(format!("! {}", inst.title))
        } else if is_fav {
            Cow::Owned(format!("* {}", inst.title))
        } else {
            Cow::Borrowed(inst.title.as_str())
        };

        let status_w = unicode_width::UnicodeWidthStr::width(status_glyph);
        let trailing_status = status_w + 1; // glyph + 1-col right breathing room
        let used_prefix = indent.len() + logo_pad_cols;
        let max_title_cols = list_w.saturating_sub(used_prefix + trailing_status + 1);
        let display_title = if max_title_cols > 0 {
            truncate_to_width(raw_title.as_ref(), max_title_cols)
        } else {
            String::new()
        };

        // Mirror `render_item_line`: color the session title directly with the
        // dialogue status color (running green, waiting amber, unread bold,
        // error red, idle decay, dimmed stopped/archived) so status is
        // unmistakable at a glance on both selected and unselected cards.
        let mut title_style = title_base_style;
        if is_fav && !archived_or_trashed && !attention_snoozed && !attention_urgent {
            title_style = title_style.add_modifier(Modifier::BOLD | Modifier::UNDERLINED);
        }
        if is_selected {
            title_style = selected_row_style(title_style, theme);
        }
        if is_match {
            title_style = title_style.add_modifier(Modifier::BOLD);
        }
        let title_w = unicode_width::UnicodeWidthStr::width(display_title.as_str());
        if !display_title.is_empty() {
            row1.push(Span::styled(display_title, title_style));
        }

        let used_row1 = used_prefix + title_w;
        if used_row1 + trailing_status <= list_w {
            let pad_to_status = list_w - used_row1 - trailing_status;
            if pad_to_status > 0 {
                row1.push(Span::raw(spaces_cow(pad_to_status)));
            }
            row1.push(Span::styled(status_glyph, status_style));
            row1.push(Span::raw(" "));
        } else if used_row1 + status_w <= list_w {
            row1.push(Span::styled(status_glyph, status_style));
        }

        // --- Row 2: [indent + logo_pad] [branch / tag · age] [badge] ---
        let mut row2: Vec<Span<'static>> = Vec::with_capacity(6);
        let sub_prefix_w = indent.len() + logo_pad_cols;
        if sub_prefix_w > 0 {
            row2.push(Span::raw(spaces_cow(sub_prefix_w)));
        }

        let snooze_remaining = if in_attention {
            inst.snooze_remaining()
        } else {
            None
        };
        let age = if let Some(remaining) = snooze_remaining {
            format_snooze_remaining(remaining)
        } else {
            let age_ts = if inst.status == Status::Idle {
                inst.idle_entered_at.or(inst.last_accessed_at)
            } else {
                inst.last_accessed_at
            };
            format_relative_age_at(age_ts, now_utc)
        };

        let age_style = if is_selected {
            Style::default().fg(theme.secondary_text())
        } else {
            Style::default().fg(theme.dimmed)
        };
        let right_margin = 1usize;

        if let Some(host) = inst.ssh_host() {
            // Remote SSH card Row 2: `ssh:<host>` (accent) · remote folder · age.
            let ssh_style = if is_selected {
                selected_row_style(Style::default().fg(theme.accent), theme)
            } else {
                Style::default().fg(theme.accent)
            };
            let folder_style = if is_selected {
                Style::default().fg(theme.secondary_text())
            } else {
                Style::default().fg(theme.dimmed)
            };

            let age_reserve = if age.is_empty() { 0 } else { 3 + age.len() };
            let avail_for_meta = list_w.saturating_sub(sub_prefix_w + age_reserve + right_margin);
            let raw_ssh = format!("ssh:{host}");
            let remote_folder = compact_remote_folder(&inst.project_path, &inst.title);
            let mut used_row2 = sub_prefix_w;

            if avail_for_meta > 0 {
                let ssh_display = truncate_to_width(&raw_ssh, avail_for_meta);
                let ssh_w = unicode_width::UnicodeWidthStr::width(ssh_display.as_str());
                if !ssh_display.is_empty() {
                    row2.push(Span::styled(ssh_display, ssh_style));
                    used_row2 += ssh_w;
                }
                if !remote_folder.is_empty() {
                    let rem_for_folder =
                        list_w.saturating_sub(used_row2 + 3 + age_reserve + right_margin);
                    if rem_for_folder >= 1 {
                        let folder_display = truncate_to_width(remote_folder, rem_for_folder);
                        let folder_w =
                            unicode_width::UnicodeWidthStr::width(folder_display.as_str());
                        if !folder_display.is_empty() {
                            row2.push(Span::styled(
                                " · ",
                                Style::default().fg(theme.chrome_border()),
                            ));
                            row2.push(Span::styled(folder_display, folder_style));
                            used_row2 += 3 + folder_w;
                        }
                    }
                }
            }

            if !age.is_empty() {
                let sep_w = if used_row2 > sub_prefix_w { 3 } else { 0 };
                if used_row2 + sep_w + age.len() + right_margin <= list_w {
                    if sep_w > 0 {
                        row2.push(Span::styled(
                            " · ",
                            Style::default().fg(theme.chrome_border()),
                        ));
                    }
                    row2.push(Span::styled(age, age_style));
                }
            }

            return (Line::from(row1), Some(Line::from(row2)));
        }

        let branch_label: Cow<'_, str> =
            compute_row_tag(inst, self.row_tag_mode, self.active_profile.is_none())
                .and_then(|t| {
                    let trimmed = t.content.trim();
                    if trimmed.is_empty() {
                        None
                    } else if self.row_tag_mode == RowTagMode::Branch {
                        Some(Cow::Owned(trimmed.to_string()))
                    } else {
                        Some(Cow::Owned(format!("[{trimmed}]")))
                    }
                })
                .or_else(|| {
                    inst.workspace_info
                        .as_ref()
                        .map(|ws| ws.branch.as_str())
                        .or_else(|| inst.worktree_info.as_ref().map(|wt| wt.branch.as_str()))
                        .map(|b| b.rsplit('/').next().unwrap_or(b).trim())
                        .filter(|s| !s.is_empty())
                        .map(Cow::Borrowed)
                })
                .unwrap_or_else(|| {
                    let folder = std::path::Path::new(&inst.project_path)
                        .file_name()
                        .and_then(|n| n.to_str())
                        .unwrap_or("");
                    if folder.is_empty() || folder == inst.title {
                        Cow::Borrowed("")
                    } else {
                        Cow::Borrowed(folder)
                    }
                });

        let badge_text: Option<&'static str> =
            if inst.is_structured() && self.view_mode != ViewMode::Terminal {
                Some(" [structured]")
            } else if self.view_mode == ViewMode::Terminal && inst.is_sandboxed() {
                Some(match self.get_terminal_mode(id) {
                    TerminalMode::Container => " [container]",
                    TerminalMode::Host => " [host]",
                })
            } else if inst.is_structured() {
                Some(" [structured]")
            } else {
                None
            };

        let age_w = if age.is_empty() { 0 } else { 3 + age.len() }; // " · " + age
        let badge_w = badge_text.map_or(0, str::len);

        // Prioritize branch + age; include mode badge when it fits cleanly.
        let show_badge =
            badge_text.is_some() && sub_prefix_w + 4 + age_w + badge_w + right_margin <= list_w;
        let suffix_reserve = age_w + if show_badge { badge_w } else { 0 } + right_margin;
        let max_branch_cols = list_w.saturating_sub(sub_prefix_w + suffix_reserve);
        let display_branch = if max_branch_cols > 0 && !branch_label.is_empty() {
            truncate_to_width(branch_label.as_ref(), max_branch_cols)
        } else {
            String::new()
        };

        let branch_style = if is_selected {
            let base = Style::default().fg(theme.branch);
            if has_min_contrast(
                theme.branch,
                theme.session_selection,
                SELECTED_ROW_CONTRAST_RATIO,
            ) {
                base
            } else {
                Style::default().fg(theme.text)
            }
        } else {
            Style::default().fg(theme.dimmed)
        };
        let branch_w = unicode_width::UnicodeWidthStr::width(display_branch.as_str());
        if !display_branch.is_empty() {
            row2.push(Span::styled(display_branch, branch_style));
        }
        if !age.is_empty() {
            let used_so_far = sub_prefix_w + branch_w;
            if used_so_far + age_w + right_margin <= list_w {
                if branch_w > 0 {
                    row2.push(Span::styled(
                        " · ",
                        Style::default().fg(theme.chrome_border()),
                    ));
                }
                row2.push(Span::styled(age, age_style));
            }
        }
        if show_badge {
            if let Some(badge) = badge_text {
                let badge_style = Style::default().fg(theme.sandbox);
                row2.push(Span::styled(
                    badge,
                    if is_selected {
                        selected_row_style(badge_style, theme)
                    } else {
                        badge_style
                    },
                ));
            }
        }

        (Line::from(row1), Some(Line::from(row2)))
    }

    /// Refresh preview cache if needed (session changed, dimensions changed, or timer expired)
    // pub(super) so unit tests in `super::tests` can exercise the
    // cache-preservation behavior added with the kill-switch fix
    // without standing up a full render pipeline.
    /// Keep the live-send tmux pane sized to the preview's visible output area.
    ///
    /// No-op unless live-send is currently targeting `target`: without that gate,
    /// viewing the Agent pane while live-on-Terminal would resize the *terminal*
    /// pane (the worker is bound to it) to Agent-view dimensions, mis-fitting the
    /// shell the user is typing into. Deduped against `live_send_last_resize`
    /// (shared, since only one target is live at a time) so we only fire when the
    /// user enters live mode or the preview pane is resized (terminal resize,
    /// divider drag, layout flip). Each `refresh_*_cache_if_needed` calls this
    /// with its own target so the three copies stay in lockstep.
    fn resize_live_pane_if_target(
        &mut self,
        target: live_send::LiveSendTarget,
        width: u16,
        height: u16,
    ) {
        let targets_this_pane = self.live_send.as_ref().is_some_and(|s| s.target == target);
        if !targets_this_pane || width == 0 || height == 0 {
            return;
        }
        // Never flood the live pane with intermediate SIGWINCH reflows while
        // the docked media split or sidebar glide is sliding; fire one clean
        // resize the instant the animation settles.
        if self.is_media_animating() {
            self.anim_settle_resize_pending = true;
            return;
        }
        let next = (width, height);
        if self.live_send_last_resize != Some(next) {
            if let Some(worker) = &self.live_send_worker {
                worker.resize(width, height);
            }
            self.live_send_last_resize = Some(next);
            self.preview_wake.notify_one();
        }
    }

    /// Enqueue a passive (non-live) `tmux resize-window` off the UI render
    /// thread so opening/closing the docked media split or collapsing the
    /// sidebar never stalls frame pacing with synchronous tmux forks.
    fn dispatch_passive_resize_async(&mut self, tmux_name: String, width: u16, height: u16) {
        if width == 0 || height == 0 {
            return;
        }
        let worker = self.passive_resize_worker.get_or_insert_with(|| {
            live_send::PassiveResizeWorker::spawn(self.preview_wake.clone())
        });
        let capture_wake = self
            .preview_capture_worker
            .as_ref()
            .map(live_send::LiveCaptureWorker::waker);
        worker.request(tmux_name, width, height, capture_wake);
    }

    /// Pre-fire ONE off-thread resize to the exact final settled chat geometry
    /// at the start of a docked media split or sidebar slide animation so tmux
    /// and the agent reflow in parallel with the ~150ms glide instead of
    /// waiting until after the animation finishes.
    fn prefire_settled_preview_resize(&mut self, outer_area: Rect) {
        if !self.is_media_animating() || !matches!(self.view_mode, ViewMode::Structured) {
            return;
        }
        let Some(id) = self.selected_session.clone() else {
            return;
        };
        let Some(inst) = self.get_instance(&id) else {
            return;
        };
        if inst.is_archived() || inst.is_trashed() || inst.is_structured() {
            return;
        }
        let tmux_name = crate::tmux::Session::resolve_name(&inst.id, &inst.title);
        let info_h = preview::agent_info_height(inst);

        // Compute the final outer width once any active sidebar glide finishes.
        let mut settled_outer = outer_area;
        if let Some(anim) = self.sidebar_anim {
            let avail = self.main_area_width;
            if avail > 0 {
                let final_w = if anim.to_collapsed {
                    avail.saturating_sub(responsive::COLLAPSED_STRIP_WIDTH.min(avail))
                } else {
                    let list_w = self
                        .list_width
                        .min(avail.saturating_sub(responsive::PREVIEW_MIN_WIDTH.saturating_add(1)))
                        .max(10);
                    avail.saturating_sub(list_w.saturating_add(1))
                };
                settled_outer.width = final_w;
            }
        }

        // Apply the final docked media split geometry (opening -> 55% chat,
        // closing -> 100% chat).
        let chat_outer = if self
            .media_preview
            .as_ref()
            .is_some_and(|m| m.is_docked() && !m.is_closing())
        {
            if settled_outer.width >= 68 {
                let target_w = ((settled_outer.width as f32) * 0.45).round() as u16;
                let chat_w = settled_outer
                    .width
                    .saturating_sub(target_w.saturating_add(1));
                Rect {
                    width: chat_w.max(20),
                    ..settled_outer
                }
            } else if settled_outer.height >= 16 {
                let target_h = ((settled_outer.height as f32) * 0.50).round() as u16;
                let chat_h = settled_outer.height.saturating_sub(target_h);
                Rect {
                    height: chat_h.max(6),
                    ..settled_outer
                }
            } else {
                return;
            }
        } else {
            settled_outer
        };

        // Mirror Block::ALL + Padding::horizontal(1) + PreviewLayout::compute.
        let inner = Rect {
            x: 0,
            y: 0,
            width: chat_outer.width.saturating_sub(4),
            height: chat_outer.height.saturating_sub(2),
        };
        let compact = chat_outer.width < responsive::STACKED_BREAKPOINT;
        let output =
            preview::PreviewLayout::compute(inner, compact, self.show_preview_info, info_h).output;
        if output.width == 0 || output.height == 0 {
            return;
        }

        let in_live_agent = self
            .live_send
            .as_ref()
            .is_some_and(|s| s.target == live_send::LiveSendTarget::Agent);
        if in_live_agent {
            let next = (output.width, output.height);
            if self.live_send_last_resize != Some(next) {
                if let Some(worker) = &self.live_send_worker {
                    worker.resize(output.width, output.height);
                }
                self.live_send_last_resize = Some(next);
            }
        } else if self.live_send.is_none() {
            let want = (id, output.width, output.height);
            if self.anim_prefired_resize.as_ref() != Some(&want)
                && self.preview_pane_synced.as_ref() != Some(&want)
            {
                self.dispatch_passive_resize_async(tmux_name, output.width, output.height);
                self.anim_prefired_resize = Some(want);
            }
        }
    }

    /// Shared core for the four `refresh_*_preview_cache_if_needed` methods.
    /// They all run the same needs-refresh gate (session id / dimensions /
    /// scroll-exceeds / 250ms timer) and the same capture, cache-update, and
    /// scroll-clamp body; they differ only in which cache field they target,
    /// where the capture comes from, and whether live-send forces a refresh.
    ///
    /// `select` is called twice: once for the gate, once to write the result.
    /// `capture` runs between those two borrows so it can take a shared `&self`
    /// to reach `get_instance`. It returns `None` to leave the cache untouched:
    /// the agent uses that for its live-send preserve-last-good kill switch
    /// (#1501); the terminal/tool wrappers use it when the instance has gone
    /// away, matching the original "only write inside `if let Some(inst)`".
    ///
    /// `force` bypasses the idle throttle; the agent passes `in_live` here so
    /// every render refreshes the preview in live-send mode (see the throttle
    /// note in `refresh_preview_cache_if_needed`), the others pass `false`.
    fn observe_worker_pulse(&mut self) -> bool {
        let Some(worker) = self.preview_capture_worker.as_ref() else {
            self.preview_worker_pulse = None;
            return false;
        };
        let (alive, next) =
            worker_pulse_step(worker.cycles(), self.preview_worker_pulse, Instant::now());
        self.preview_worker_pulse = next;
        alive
    }

    fn refresh_preview_cache_core(
        &mut self,
        width: u16,
        height: u16,
        force: bool,
        select: fn(&mut Self) -> &mut super::PreviewCache,
        capture: impl FnOnce(&Self, &str, usize) -> Option<String>,
    ) {
        let Some(id) = self.selected_session.clone() else {
            return;
        };
        let scroll_offset = self.preview_scroll_offset;
        let frozen = self.preview_is_frozen();
        let visible_rows = self.preview_visible_rows;
        let worker_covers_idle = self.observe_worker_pulse();
        let worker_is_vt = self
            .preview_capture_worker
            .as_ref()
            .is_some_and(|worker| worker.vt_active());

        let animating = self.is_media_animating();
        let cache = select(self);
        let idle_elapsed = cache.last_refresh.elapsed().as_millis();
        // While a layout slide animation (docked media split or sidebar glide)
        // is in flight, hold the cached snapshot instead of running synchronous
        // `tmux capture-pane` forks on every intermediate width. Once settled,
        // the first frame immediately sees `cache.dimensions != (width, height)`
        // and refreshes cleanly at the final geometry.
        let needs_refresh = force
            || cache.session_id.as_ref() != Some(&id)
            || (!animating
                && (cache.dimensions != (width, height)
                    || capture_window_stale(
                        frozen,
                        cache.captured_lines,
                        height,
                        visible_rows,
                        scroll_offset,
                    )
                    || idle_poll_due(frozen, idle_elapsed, worker_covers_idle, worker_is_vt)));
        if !needs_refresh {
            return;
        }

        let capture_lines = capture_lines_for(height, scroll_offset);
        let Some(content) = capture(self, id.as_str(), capture_lines) else {
            return;
        };

        let captured_lines = select(self).store_capture(content, id, (width, height));

        self.preview_scroll_offset = clamp_scroll_to_capture(
            self.preview_scroll_offset,
            captured_lines,
            self.preview_visible_rows,
        );
    }

    /// tmux session name backing the pane the preview currently shows, as a
    /// function of the selected session and view mode (and, for Terminal,
    /// the host/container sub-mode). `None` when nothing is selected. Drives
    /// `sync_preview_capture_worker`.
    pub(super) fn displayed_pane_tmux_name(&self) -> Option<String> {
        let id = self.selected_session.as_ref()?;
        let inst = self.get_instance(id)?;
        let name = match &self.view_mode {
            ViewMode::Structured => crate::tmux::Session::resolve_name(&inst.id, &inst.title),
            ViewMode::Terminal => {
                let mode = if inst.is_sandboxed() {
                    self.get_terminal_mode(id)
                } else {
                    TerminalMode::Host
                };
                match mode {
                    TerminalMode::Host => {
                        crate::tmux::TerminalSession::resolve_name(&inst.id, &inst.title)
                    }
                    TerminalMode::Container => {
                        crate::tmux::ContainerTerminalSession::resolve_name(&inst.id, &inst.title)
                    }
                }
            }
            ViewMode::Tool(tool) => crate::tmux::ToolSession::new(&inst.id, &inst.title, tool)
                .session_name()
                .to_string(),
        };
        Some(name)
    }

    /// Point the off-thread capture worker at `desired` (the displayed
    /// pane's tmux session), then retune its cadence to live-send vs. idle.
    /// One long-lived worker is spawned lazily on first use and retargeted
    /// in place (no per-switch respawn); an empty target idles it. Cheap and
    /// idempotent when the target is unchanged, so render calls it every
    /// frame. This is what keeps the worker tracking whatever the user is
    /// looking at instead of only the agent during live-send.
    pub(super) fn sync_preview_capture_worker(&mut self, desired: Option<String>) {
        // Don't spawn the worker until there's actually something to show.
        if desired.is_none() && self.preview_capture_worker.is_none() {
            self.preview_capture_target = None;
            return;
        }
        if self.preview_capture_worker.is_none() {
            let worker = live_send::LiveCaptureWorker::spawn(self.preview_wake.clone());
            // Shell terminals use capture-pane's authoritative cell snapshot.
            // Their prompt repaint can transiently expose a PROMPT_EOL_MARK to
            // a pipe-pane seed, producing a visible false frame before the
            // grid reconciles. The capture path is slower but has no seed
            // handoff, and live input still uses the existing send-keys path.
            worker.set_vt_enabled(self.view_mode.preview_vt_enabled(self.vt_live_enabled));
            worker.set_clipboard_capture_enabled(self.agent_clipboard_forward);
            self.preview_capture_worker = Some(worker);
        }
        if self.preview_capture_target != desired {
            if let Some(worker) = self.preview_capture_worker.as_ref() {
                worker.set_target(desired.clone().unwrap_or_default());
            }
            self.preview_capture_target = desired;
            self.preview_worker_pulse = None;
            // New pane under the pointer: drop the hover dedup cell so a
            // stationary pointer still reports its cell to the new agent.
            self.hover_forward_cell = None;
        }
        // Fast cadence only when the displayed pane IS the live-send target.
        // Viewing the agent while live-send points at a terminal (or vice
        // versa) leaves this preview a background view, so it stays on the
        // idle interval instead of forking every 25ms.
        let live = self
            .live_send
            .as_ref()
            .is_some_and(|s| self.preview_capture_target.as_deref() == Some(s.tmux_name.as_str()));
        // Terminal / container panes forward empty captures so a cleared
        // shell drops its stale text; agent / tool panes preserve the
        // last-good frame (the #1501 kill switch). The policy follows the
        // displayed pane, not just the live-send target, so a backgrounded
        // terminal preview clears the same way the live one does.
        let forward_empty = matches!(self.view_mode, ViewMode::Terminal);
        if let Some(worker) = self.preview_capture_worker.as_ref() {
            worker.set_live(live);
            worker.set_forward_empty(forward_empty);
            worker.set_vt_enabled(self.view_mode.preview_vt_enabled(self.vt_live_enabled));
            worker.set_clipboard_capture_enabled(self.agent_clipboard_forward);
        }
    }

    /// If the capture worker has fresh content, store it into `select`'s
    /// cache and report `true` so the caller skips the synchronous fork.
    /// Returns `false` when the worker has nothing new (cold start, or an
    /// idle/unchanged pane), leaving the caller's `refresh_preview_cache_core`
    /// to populate the cache once via the fork gate. Steady state across
    /// every view goes through here, so `tmux capture-pane` stays off the
    /// render thread.
    /// Whether the preview holds its captured snapshot instead of following
    /// live output. Decision lives in the pure [`preview_frozen`] helper so it
    /// is unit-tested away from a live `HomeView`.
    pub(in crate::tui) fn preview_is_frozen(&self) -> bool {
        preview_frozen(self.preview_scroll_offset, self.preview_selection.is_some())
    }

    fn apply_worker_capture(
        &mut self,
        width: u16,
        height: u16,
        select: fn(&mut Self) -> &mut super::PreviewCache,
    ) -> bool {
        let Some(id) = self.selected_session.clone() else {
            return false;
        };
        // Frozen (reading scrollback, or a selection is in flight): don't apply
        // the worker's live frames. Falling through leaves the held snapshot in
        // place; `refresh_preview_cache_core` won't re-capture it either (its
        // idle poll is gated on `!frozen`), so nothing shifts under the user.
        if self.preview_is_frozen() {
            return false;
        }
        let scroll_offset = self.preview_scroll_offset;
        let capture_lines = capture_lines_for(height, scroll_offset);
        let Some(worker) = self.preview_capture_worker.as_ref() else {
            return false;
        };
        worker.set_capture_lines(capture_lines);
        let Some(content) = worker.take_latest() else {
            return false;
        };
        let animating = self.is_media_animating();
        let cache = select(self);
        // While a cold-starting/resuming pane is showing a persisted last-screen
        // snapshot, ignore blank/reset-only initial boot frames from the worker
        // so the user never sees a blank flash before the agent draws frame 1.
        if cache.is_snapshot
            && cache.session_id.as_deref() == Some(id.as_str())
            && !crate::session::snapshots::has_visible_content(&content)
        {
            return true;
        }
        // Preserve the real tmux dimensions while sliding so intermediate
        // animation widths don't mask the post-settle dimension check.
        let store_dims = if animating && cache.session_id.as_deref() == Some(id.as_str()) {
            cache.dimensions
        } else {
            (width, height)
        };
        let captured_lines = cache.store_capture(content, id, store_dims);
        // `set_capture_lines` is async, so this frame may carry a capture
        // produced under a smaller line budget (the user just scrolled back
        // or the pane grew). If it doesn't cover the requested window, fall
        // through so `refresh_preview_cache_core` does a one-off synchronous
        // catch-up instead of clamping the offset against an undersized
        // capture and snapping the preview toward the live edge.
        //
        // An *exhausted* capture (fewer lines than requested because the pane
        // simply has no more, e.g. an alternate-screen agent with no scrollback)
        // is not undersized: forwarding it to the synchronous catch-up would fork
        // `capture-pane` on the render thread every frame and never do better, so
        // apply it and keep the worker's off-thread capture in play.
        if scroll_exceeds_cache(captured_lines, height, scroll_offset)
            && !capture_is_exhausted(captured_lines, capture_lines)
        {
            return false;
        }
        self.preview_scroll_offset =
            clamp_scroll_to_capture(scroll_offset, captured_lines, self.preview_visible_rows);
        true
    }

    pub(super) fn refresh_preview_cache_if_needed(&mut self, width: u16, height: u16) {
        // Forward an agent's OSC 52 copy to the host clipboard (#2420). The
        // VT reader extracts it from the raw pane stream (the vt100 grid
        // drops the escape, and with no attached tmux client `set-clipboard`
        // has nobody to forward to), the capture worker relays it here, and
        // `copy_to_clipboard` delivers it the same way preview drag-select
        // copies do: platform helper + OSC 52 re-emitted to the user's real
        // terminal. Applied on the render thread so the re-emitted escape
        // can't interleave with a frame flush. Drained unconditionally and
        // gated at the forward: a copy that arrives while the setting is
        // disabled must be discarded, not parked in the slot to clobber the
        // user's clipboard whenever the setting is later re-enabled.
        if let Some(text) = self
            .preview_capture_worker
            .as_ref()
            .and_then(|worker| worker.take_agent_clipboard())
        {
            if self.agent_clipboard_forward {
                crate::tui::clipboard::copy_to_clipboard(&text);
            }
        }
        // The off-thread `LiveCaptureWorker` (retargeted to this pane by
        // `sync_preview_capture_worker` in `render_preview`) keeps fresh
        // content flowing on its own thread; `apply_worker_capture` below
        // just applies the newest it has produced. The synchronous fork via
        // `refresh_preview_cache_core` remains only as the cold-start /
        // worker-empty fallback (its 250ms gate still applies there). This
        // moves the per-frame capture cost (~8.5ms on macOS, ~90% of a
        // frame; the `tui.render` `capture_us` trace measures it) off the
        // render thread for every view, not just agent live-send.
        let in_live = self.live_send.is_some();
        // While in live-send mode, keep the agent's tmux pane sized to the
        // preview's visible output area so it renders directly into view.
        self.resize_live_pane_if_target(live_send::LiveSendTarget::Agent, width, height);

        // Outside live-send nothing keeps the agent's pane sized to the
        // preview's output area. A full-screen agent is sized to whatever
        // terminal it was last attached from (usually the full window), so it
        // renders taller than the preview and the bottom-anchored capture
        // clips the top rows; opening the info header shrinks the area and
        // clips even more. Resize the detached pane to the output geometry so
        // the preview is WYSIWYG. Deduped per (session, w, h) so the 250ms poll
        // doesn't SIGWINCH-storm the agent; the dedup is invalidated on attach
        // and on live enter/exit, where the real window size changes under us.
        // Live-send owns its own resize through the worker above, so skip there.
        let animating = self.is_media_animating();
        let post_anim_settle = if animating {
            self.anim_settle_resize_pending = true;
            self.preview_pane_pending = None;
            false
        } else {
            std::mem::take(&mut self.anim_settle_resize_pending)
        };
        if !animating && !in_live && width > 0 && height > 0 {
            if let Some(id) = self.selected_session.clone() {
                let want = (id, width, height);
                // If we already pre-fired this exact resize off-thread at the
                // start of the slide animation, record it synced without
                // firing a duplicate tmux resize.
                if self.anim_prefired_resize.as_ref() == Some(&want) {
                    self.preview_pane_synced = Some(want);
                    self.preview_pane_pending = None;
                    self.anim_prefired_resize = None;
                } else {
                    self.anim_prefired_resize = None;
                    // Right after a slide animation settles, skip the extra
                    // 1-frame debounce so the dialogue pane snaps to its final
                    // geometry immediately (still a no-op if already `InSync`).
                    if post_anim_settle && self.preview_pane_synced.as_ref() != Some(&want) {
                        self.preview_pane_pending = Some(want.clone());
                    }
                    match passive_resize_step(
                        &want,
                        self.preview_pane_synced.as_ref(),
                        self.preview_pane_pending.as_ref(),
                    ) {
                        PassiveResizeStep::InSync => self.preview_pane_pending = None,
                        PassiveResizeStep::Arm => {
                            self.preview_pane_pending = Some(want);
                            self.preview_wake.notify_one();
                        }
                        PassiveResizeStep::Fire => {
                            if let Some(session) = self
                                .get_instance(&want.0)
                                .and_then(|inst| inst.tmux_session().ok())
                                .filter(|s| s.exists())
                            {
                                self.dispatch_passive_resize_async(
                                    session.name().to_string(),
                                    width,
                                    height,
                                );
                                self.preview_pane_synced = Some(want);
                                self.preview_pane_pending = None;
                            }
                        }
                    }
                }
            }
        }

        // Apply the worker's latest capture if it has fresh content; that's
        // the steady-state path and never forks. Only a cold start (worker
        // just retargeted) or an idle/unchanged pane falls through to the
        // synchronous fork below.
        if self.apply_worker_capture(width, height, |s| &mut s.preview_cache) {
            return;
        }

        // Cold-start / fallback capture via the fork-based path
        // (`Session::capture_pane` via the instance helper). The
        // 250ms gate in `refresh_preview_cache_core` keeps this from forking
        // every frame; in steady state the worker above satisfies the render.
        //
        // Live vs. non-live failure semantics differ. In live mode an empty
        // capture (which is what `Session::capture_pane` returns when
        // the session is gone OR tmux had a transient hiccup) preserves the
        // last-known-good capture so the preview doesn't flash blank (the
        // kill-switch behavior introduced in #1501). The capture closure
        // returns `None` for that case so the core leaves every cache field
        // alone, including `session_id` and `dimensions`, which document
        // "what's in `content`" and would lie if updated past a stale snapshot.
        // Outside live mode the empty content surfaces as "No output
        // available", the intended signal that the underlying session is gone.
        self.refresh_preview_cache_core(
            width,
            height,
            false,
            |s| &mut s.preview_cache,
            |s, id, capture_lines| {
                let in_live = s
                    .live_send
                    .as_ref()
                    .is_some_and(|st| st.target == live_send::LiveSendTarget::Agent);
                // Only treat an empty fork capture as "preserve the existing
                // cache" when the cache is FOR THIS SAME SESSION. If the user
                // just switched live-send from session A to session B and B's
                // first capture comes back empty, holding the kill-switch would
                // leave A's content on screen under B's header. Cross-session we
                // always overwrite, falling back to an empty body (the same
                // "session looks gone" signal the non-live path uses).
                let same_session = s.preview_cache.session_id.as_deref() == Some(id);
                // Composited in BOTH modes, matching what the worker publishes.
                // This fallback also runs on every idle refresh (the worker
                // dedups unchanged frames, so it has nothing to hand over), so a
                // pane-0-only capture here would clobber the worker's composite
                // a beat after each keystroke and leave the split visible for
                // only one frame at a time. On an unsplit window this returns
                // the pane bytes verbatim, so nothing changes there.
                let fork_capture = s
                    .get_instance(id)
                    .and_then(|inst| inst.capture_output_composited(capture_lines).ok());
                let holding_snapshot = s.preview_cache.is_snapshot && same_session;
                let is_starting = s
                    .get_instance(id)
                    .is_some_and(|inst| inst.status == Status::Starting);
                if in_live || (holding_snapshot && is_starting) {
                    match fork_capture {
                        Some(content)
                            if crate::session::snapshots::has_visible_content(&content) =>
                        {
                            Some(content)
                        }
                        _ if same_session => None,
                        _ => Some(String::new()),
                    }
                } else if holding_snapshot {
                    // Frame-1 preloaded snapshot for a live session: keep it
                    // visible until a non-blank capture arrives (prevents blank
                    // Frame-1 flash before SESSION_CACHE / VtChannel warms).
                    match fork_capture {
                        Some(content)
                            if crate::session::snapshots::has_visible_content(&content) =>
                        {
                            Some(content)
                        }
                        _ => None,
                    }
                } else {
                    Some(fork_capture.unwrap_or_default())
                }
            },
        );
    }

    /// Refresh terminal preview cache if needed (for host terminals)
    pub(super) fn refresh_terminal_preview_cache_if_needed(&mut self, width: u16, height: u16) {
        // Symmetric with `refresh_preview_cache_if_needed`: when live-send
        // is pointed at the host-terminal pane, keep its tmux pane sized to
        // the visible output area so a window resize or info-header toggle
        // reflows the shell instead of waiting for a live-mode re-enter.
        self.resize_live_pane_if_target(live_send::LiveSendTarget::Terminal, width, height);
        // Worker (retargeted to this pane in `render_preview`) drives the
        // steady-state refresh fork-free; the core below is the cold-start /
        // empty-worker fallback.
        if self.apply_worker_capture(width, height, |s| &mut s.terminal_preview_cache) {
            return;
        }
        self.refresh_preview_cache_core(
            width,
            height,
            false,
            |s| &mut s.terminal_preview_cache,
            |s, id, capture_lines| {
                s.get_instance(id).map(|inst| {
                    inst.terminal_tmux_session()
                        .and_then(|sess| sess.capture_window_composited(capture_lines))
                        .unwrap_or_default()
                })
            },
        );
    }

    /// Refresh container terminal preview cache if needed
    fn refresh_container_terminal_preview_cache_if_needed(&mut self, width: u16, height: u16) {
        // Symmetric with `refresh_preview_cache_if_needed`: when live-send
        // is pointed at the in-container shell, keep its tmux pane sized to
        // the visible output area so a window resize or info-header toggle
        // reflows immediately.
        self.resize_live_pane_if_target(
            live_send::LiveSendTarget::ContainerTerminal,
            width,
            height,
        );
        if self.apply_worker_capture(width, height, |s| &mut s.container_terminal_preview_cache) {
            return;
        }
        self.refresh_preview_cache_core(
            width,
            height,
            false,
            |s| &mut s.container_terminal_preview_cache,
            |s, id, capture_lines| {
                s.get_instance(id).map(|inst| {
                    inst.container_terminal_tmux_session()
                        .and_then(|sess| sess.capture_window_composited(capture_lines))
                        .unwrap_or_default()
                })
            },
        );
    }

    pub(super) fn refresh_tool_preview_cache_if_needed(
        &mut self,
        width: u16,
        height: u16,
        tool_name: &str,
    ) {
        // Symmetric with `refresh_terminal_preview_cache_if_needed` /
        // `refresh_container_terminal_preview_cache_if_needed`: when live-send
        // is pointed at this tool pane (lazygit, yazi, etc.), keep its tmux
        // pane sized to the visible output area so a window resize or
        // info-header toggle reflows immediately.
        self.resize_live_pane_if_target(
            live_send::LiveSendTarget::Tool(tool_name.to_string()),
            width,
            height,
        );
        if self.apply_worker_capture(width, height, |s| &mut s.tool_preview_cache) {
            return;
        }
        self.refresh_preview_cache_core(
            width,
            height,
            false,
            |s| &mut s.tool_preview_cache,
            |s, id, capture_lines| {
                s.get_instance(id).map(|inst| {
                    crate::tmux::ToolSession::new(&inst.id, &inst.title, tool_name)
                        .capture_window_composited(capture_lines)
                        .unwrap_or_default()
                })
            },
        );
    }

    /// `captured_lines` from whichever preview cache is currently on screen.
    /// Both the preview's own scroll indicator and the live-send footer need
    /// the active view's line count; reading `preview_cache` (the Agent cache)
    /// unconditionally shows a stale or empty `[offset/max]` in Terminal or
    /// Tool live mode, where a different cache backs the visible output.
    /// Record the output pane's text layout for the drag-select handlers.
    /// `total_lines` is the parsed scrollback length; `first_line` is
    /// derived from the same `compute_scroll` the renderer feeds to
    /// `Paragraph::scroll`, so the snapshot agrees cell-for-cell with what
    /// was painted this frame.
    fn set_preview_text_view(&mut self, pane: Rect, total_lines: usize) {
        let first_line = preview::compute_scroll(
            total_lines,
            pane.height as usize,
            self.preview_scroll_offset,
        );
        self.preview_text_view = crate::tui::home::PreviewTextView {
            pane,
            first_line: first_line as usize,
            total_lines,
        };
    }

    /// The preview cache backing whatever the pane currently shows,
    /// resolving the sandbox container-vs-host split for Terminal view.
    /// Shared by the scroll clamp, the scroll indicator, and the
    /// drag-select copy so they all read the same content the renderer
    /// painted.
    pub(super) fn active_preview_cache(&self) -> &super::PreviewCache {
        match &self.view_mode {
            ViewMode::Structured => &self.preview_cache,
            ViewMode::Tool(_) => &self.tool_preview_cache,
            ViewMode::Terminal => {
                let mode = self
                    .selected_session
                    .as_ref()
                    .and_then(|id| self.get_instance(id).map(|inst| (id, inst)))
                    .map(|(id, inst)| {
                        if inst.is_sandboxed() {
                            self.get_terminal_mode(id)
                        } else {
                            TerminalMode::Host
                        }
                    })
                    .unwrap_or(TerminalMode::Host);
                match mode {
                    TerminalMode::Container => &self.container_terminal_preview_cache,
                    TerminalMode::Host => &self.terminal_preview_cache,
                }
            }
        }
    }

    fn active_captured_lines(&self) -> usize {
        self.active_preview_cache().captured_lines
    }

    pub(super) fn preview_plain_text(&self) -> String {
        if let Some(parsed) = self.preview_cache.parsed_text.as_ref() {
            let mut out = String::new();
            for line in &parsed.lines {
                for span in &line.spans {
                    out.push_str(span.content.as_ref());
                }
                out.push('\n');
            }
            out
        } else {
            self.preview_cache.content.clone()
        }
    }

    fn render_preview(&mut self, frame: &mut Frame, area: Rect, theme: &Theme, layout: PaneLayout) {
        // Auto-close a docked media split when the user switches to a different
        // session so Session A's PDF never lingers beside Session B's chat.
        if self.media_preview.as_ref().is_some_and(|m| {
            m.is_docked() && self.selected_session.as_deref() != Some(m.session_id())
        }) {
            self.media_preview = None;
        }

        if self.system_health_open {
            self.preview_outer_area = area;
            self.preview_area = area;
            self.preview_pane_area = area;
            self.preview_visible_rows = area.height as usize;
            self.sync_preview_capture_worker(None);
            crate::tui::components::diagnostics::render_system_health(
                frame,
                area,
                theme,
                &self.metrics,
                self.system_health_scroll,
            );
            return;
        }

        // Pre-fire ONE off-thread resize to the exact final settled chat width
        // at the start of any docked media split or sidebar glide so tmux and
        // the agent reflow in parallel with the slide animation.
        self.prefire_settled_preview_resize(area);

        // Side-by-side docked media preview with smooth cubic ease-out slide-in /
        // slide-out motion and a 1-column floating gutter between the live chat
        // card and the media card.
        let area = if self.media_preview.as_ref().is_some_and(|m| m.is_docked()) {
            let progress = self
                .media_preview
                .as_ref()
                .map_or(1.0, |m| m.docked_slide_progress());
            if area.width >= 68 {
                let target_w = ((area.width as f32) * 0.45).round() as u16;
                let animated_w = ((target_w as f32) * progress).round() as u16;
                if animated_w >= 8 && area.width > animated_w + 21 {
                    let split = Layout::default()
                        .direction(Direction::Horizontal)
                        .constraints([
                            Constraint::Min(20),
                            Constraint::Length(1),
                            Constraint::Length(animated_w),
                        ])
                        .split(area);
                    frame.render_widget(
                        Block::default().style(Style::default().bg(theme.background)),
                        split[1],
                    );
                    if let Some(ref mut media) = self.media_preview {
                        media.render_docked(frame, split[2], theme);
                    }
                    split[0]
                } else {
                    area
                }
            } else if area.height >= 16 {
                let target_h = ((area.height as f32) * 0.50).round() as u16;
                let animated_h = ((target_h as f32) * progress).round() as u16;
                if animated_h >= 6 && area.height > animated_h + 7 {
                    let split = Layout::default()
                        .direction(Direction::Vertical)
                        .constraints([Constraint::Min(6), Constraint::Length(animated_h)])
                        .split(area);
                    if let Some(ref mut media) = self.media_preview {
                        media.render_docked(frame, split[1], theme);
                    }
                    split[0]
                } else {
                    area
                }
            } else {
                if let Some(ref mut media) = self.media_preview {
                    media.render_docked(frame, area, theme);
                }
                return;
            }
        } else {
            area
        };
        let compact = area.width < responsive::STACKED_BREAKPOINT;
        let list_focused = layout != PaneLayout::Collapsed && self.live_send.is_none();
        let preview_focus_color = theme.accent;
        let normal_list_focus_color = match self.view_mode {
            ViewMode::Structured => theme.accent,
            ViewMode::Terminal | ViewMode::Tool(_) => theme.terminal_border,
        };
        let list_focus_color = normal_list_focus_color;
        let (border_color, title_color) = if list_focused {
            // Keep the unfocused floating preview card framed in subtle
            // chrome_border while the sidebar owns focus.
            (theme.chrome_border(), theme.title)
        } else if self.live_send.is_some() {
            // Live-send mode lights up the floating preview card border.
            (preview_focus_color, preview_focus_color)
        } else {
            match self.view_mode {
                ViewMode::Structured => (theme.chrome_border(), theme.title),
                ViewMode::Terminal | ViewMode::Tool(_) => {
                    (theme.terminal_border, theme.terminal_border)
                }
            }
        };

        // Always retain the full border geometry so focus changes never shift
        // content. The inactive outline uses the surface color, then its shared
        // seam is repainted below to complete the focused list's box.
        let preview_borders = layout.preview_borders();
        let mut block = Block::default()
            .borders(preview_borders)
            .border_type(BorderType::Rounded)
            .border_style(Style::default().fg(border_color))
            .style(Style::default().bg(theme.background))
            .padding(Padding::horizontal(1));

        // In compact mode, hoist session name + status icon into the
        // outer title so the (now omitted) info header isn't missed.
        let selected_inst = self
            .selected_session
            .as_deref()
            .and_then(|id| self.get_instance(id));
        let compact_title: Option<Line<'_>> = if compact {
            selected_inst.map(|inst| {
                let idle_age = inst.idle_age();
                let is_fresh_idle = matches!(idle_age, Some(age) if age < self.idle_decay_window);
                // An archived/trashed row is parked; its preview body
                // renders the "Archived" / "Trash" placeholder. Force the
                // compact title icon to the stopped glyph so the hoisted
                // title can't show a live spinner from a stale (pre-poll)
                // status and contradict it. Error/Deleting are live
                // delete-operation states (the placeholder surfaces them
                // too), so they keep their icon.
                let (icon, icon_color) = if (inst.is_archived() || inst.is_trashed())
                    && !matches!(inst.status, Status::Error | Status::Deleting)
                {
                    (ICON_STOPPED, theme.dimmed)
                } else if inst.is_shown_dormant() {
                    // Dormant (idle-reaped, resumable) structured worker;
                    // distinct glyph + dim amber. See #2250.
                    (ICON_DORMANT, theme.dormant())
                } else {
                    match inst.status {
                        Status::Running => (spinner_running(&inst.created_at), theme.running),
                        Status::Waiting => (spinner_waiting(&inst.created_at), theme.waiting),
                        Status::Idle if is_fresh_idle => (
                            spinner_idle_fresh(&inst.created_at, inst.idle_entered_at),
                            theme.idle_color_at_age(idle_age, self.idle_decay_window),
                        ),
                        Status::Idle => (
                            ICON_IDLE,
                            theme.idle_color_at_age(idle_age, self.idle_decay_window),
                        ),
                        Status::Unknown => (ICON_UNKNOWN, theme.waiting),
                        Status::Stopped => (ICON_STOPPED, theme.dimmed),
                        Status::Error => (ICON_ERROR, theme.error),
                        Status::Starting => (spinner_starting(&inst.created_at), theme.dimmed),
                        Status::Deleting => (ICON_DELETING, theme.waiting),
                        Status::Creating => (spinner_starting(&inst.created_at), theme.accent),
                    }
                };
                Line::from(vec![
                    Span::raw(" "),
                    Span::styled(icon, Style::default().fg(icon_color)),
                    Span::raw(" "),
                    Span::styled(inst.title.as_str(), Style::default().fg(title_color).bold()),
                    Span::raw(" "),
                ])
            })
        } else {
            None
        };

        if let Some(line) = compact_title {
            block = block.title(line);
        } else {
            let title_line: Line<'_> = if let Some(inst) = selected_inst {
                let mode_tag: Option<&str> = match &self.view_mode {
                    ViewMode::Structured => self.live_send.as_ref().map(|_| "live"),
                    ViewMode::Terminal => Some("terminal"),
                    ViewMode::Tool(name) => Some(name.as_str()),
                };
                let title_style = Style::default().fg(title_color).bold();
                let mut spans = Vec::with_capacity(5);
                spans.push(Span::raw(" "));
                spans.push(Span::styled(inst.title.as_str(), title_style));
                if let Some(tag) = mode_tag {
                    spans.push(Span::styled(
                        " · ",
                        Style::default().fg(theme.chrome_border()),
                    ));
                    spans.push(Span::styled(
                        tag,
                        Style::default().fg(if self.live_send.is_some() {
                            theme.accent
                        } else {
                            theme.secondary_text()
                        }),
                    ));
                }
                spans.push(Span::raw(" "));
                Line::from(spans)
            } else {
                let title: Cow<'_, str> = match &self.view_mode {
                    ViewMode::Structured => Cow::Borrowed(" gato · ready "),
                    ViewMode::Terminal => Cow::Borrowed(" Terminal "),
                    ViewMode::Tool(name) => Cow::Owned(format!(" {} ", name)),
                };
                Line::from(Span::styled(title, Style::default().fg(title_color).bold()))
            };
            block = block.title(title_line);

            #[cfg(feature = "serve")]
            let structured_mounted =
                matches!(self.view_mode, ViewMode::Structured) && self.structured_preview.is_some();
            #[cfg(not(feature = "serve"))]
            let structured_mounted = false;
            let scroll_indicator = if !self.show_preview_info && !structured_mounted {
                let inner_height = area.height.saturating_sub(2);
                let visible_height = inner_height as usize;
                let captured_lines = self.active_captured_lines();
                format_scroll_indicator(captured_lines, visible_height, self.preview_scroll_offset)
            } else {
                None
            };

            let mut right_spans: Vec<Span<'_>> = Vec::with_capacity(6);
            if let Some(inst) = selected_inst {
                let branch = inst
                    .workspace_info
                    .as_ref()
                    .map(|ws| ws.branch.as_str())
                    .or_else(|| inst.worktree_info.as_ref().map(|wt| wt.branch.as_str()));
                let (status_label, status_color) = if inst.is_trashed() {
                    ("trashed", theme.dimmed)
                } else if inst.is_archived() {
                    ("archived", theme.dimmed)
                } else if inst.is_snoozed() {
                    ("snoozed", theme.dimmed)
                } else if inst.is_shown_dormant() {
                    ("dormant", theme.dormant())
                } else {
                    match inst.status {
                        Status::Running => ("running", theme.running),
                        Status::Waiting => ("waiting", theme.waiting),
                        Status::Idle => ("idle", theme.dimmed),
                        Status::Stopped => ("stopped", theme.dimmed),
                        Status::Error => ("error", theme.error),
                        Status::Starting => ("starting", theme.hint),
                        Status::Creating => ("creating", theme.accent),
                        Status::Deleting => ("deleting", theme.waiting),
                        Status::Unknown => ("ready", theme.dimmed),
                    }
                };
                right_spans.push(Span::raw(" "));
                if let Some(host) = inst.ssh_host() {
                    right_spans.push(Span::styled(
                        format!("ssh:{host}"),
                        Style::default().fg(theme.accent),
                    ));
                    right_spans.push(Span::styled(
                        " · ",
                        Style::default().fg(theme.chrome_border()),
                    ));
                } else if let Some(br) = branch.filter(|b| !b.is_empty()) {
                    right_spans.push(Span::styled(br, Style::default().fg(theme.branch)));
                    right_spans.push(Span::styled(
                        " · ",
                        Style::default().fg(theme.chrome_border()),
                    ));
                }
                right_spans.push(Span::styled(
                    status_label,
                    Style::default().fg(status_color),
                ));
                right_spans.push(Span::raw(" "));
            }
            if let Some(ind) = scroll_indicator {
                right_spans.push(Span::styled(ind, Style::default().fg(theme.help_key)));
            }
            if !right_spans.is_empty() {
                block = block.title_top(Line::from(right_spans).right_aligned());
            }
        }

        // Compute `inner` and render `block` before mutating `self` so title
        // spans above borrow `inst.title`, branch, and tool name without
        // per-frame String clones.
        let inner = block.inner(area);
        frame.render_widget(block, area);
        self.preview_area = inner;
        // `area` is the OUTER preview rect (the block + borders + content).
        // Stash it so `App::draw_preview_only` can call back into
        // `render_preview` with the right rect on `%output` wakes; passing
        // the inner there draws a nested block.
        self.preview_outer_area = area;
        self.diff_area = Rect::default();
        // The agent-pane sub-rect of `inner`: full inner when the info
        // header is hidden or the layout is compact, otherwise inner
        // shifted down past the info section. `Preview::render_with_cache`
        // splits the same way internally, so this mirrors what the user
        // actually sees and is what we size the tmux pane to in live mode.
        // Default to `inner`; the Agent branch below refines it if it can
        // resolve the selected instance.
        self.preview_pane_area = inner;
        // Track the rows the output body actually paints into, shared with the
        // scroll clamp and the live banner so their math matches the renderer.
        // Each view branch refines this after it resolves its real pane rect to
        // exactly `pane_area.height` (see below); the seed here is only used by
        // the no-output paths (creating / no selection).
        self.preview_visible_rows = inner.height as usize;
        // Seed the text-view snapshot inert; the output branches below
        // refine it once they know their pane rect and parsed line count.
        // Paths with no scrollback (creating / no selection) leave it here
        // so a drag-select over them does nothing.
        self.preview_text_view = crate::tui::home::PreviewTextView::default();
        // In Stacked mode the list and preview still share a horizontal seam;
        // recolor it when the list has focus. SideBySide now floats as two
        // independent rounded cards separated by a 1-column dark gutter.
        if list_focused && layout == PaneLayout::Stacked {
            let buf = frame.buffer_mut();
            for x in area.x..area.right() {
                let cell = &mut buf[(x, area.y)];
                if matches!(cell.symbol(), "─" | "╭" | "╮") {
                    cell.set_fg(list_focus_color);
                }
            }
            if area.width >= 2 {
                if buf[(area.x, area.y)].symbol() == "╭" {
                    buf[(area.x, area.y)]
                        .set_symbol("╰")
                        .set_fg(list_focus_color);
                }
                if buf[(area.right() - 1, area.y)].symbol() == "╮" {
                    buf[(area.right() - 1, area.y)]
                        .set_symbol("╯")
                        .set_fg(list_focus_color);
                }
            }
        }

        // Single instance lookup for the preview placeholder state flags.
        let selected_inst = self
            .selected_session
            .as_deref()
            .and_then(|id| self.get_instance(id));
        let selected_archived = selected_inst.is_some_and(|inst| inst.is_archived());
        let selected_trashed = selected_inst.is_some_and(|inst| inst.is_trashed());
        let is_structured_view = matches!(self.view_mode, ViewMode::Structured);
        let selected_stopped = !selected_archived
            && !selected_trashed
            && is_structured_view
            && selected_inst.is_some_and(|inst| {
                inst.last_error.as_deref() == Some(crate::session::TMUX_SESSION_GONE_ERROR)
                    || inst.status == Status::Stopped
                    || (inst.status == Status::Error && inst.last_error.is_none())
            });
        let selected_structured = !selected_archived
            && !selected_trashed
            && is_structured_view
            && selected_inst
                .is_some_and(|inst| inst.is_structured() && inst.status != Status::Creating);

        // Keep the off-thread capture worker pointed at whatever pane this
        // view shows (and tuned to live-send vs. idle cadence) before any
        // refresh reads from it. Done once here, not per-branch, so the
        // creating / no-selection / archived / stopped paths also retarget or
        // tear it down (no live pane feeds `None` so the worker stops capturing).
        let desired =
            if selected_archived || selected_trashed || selected_stopped || selected_structured {
                None
            } else {
                self.displayed_pane_tmux_name()
            };
        self.sync_preview_capture_worker(desired);

        if selected_archived {
            self.render_archived_preview(frame, inner, theme);
            self.paint_preview_selection(frame, theme);
            return;
        }

        if selected_trashed {
            self.render_trashed_preview(frame, inner, theme);
            self.paint_preview_selection(frame, theme);
            return;
        }

        if selected_stopped {
            self.render_stopped_preview(frame, inner, theme, compact);
            self.paint_preview_selection(frame, theme);
            return;
        }

        if selected_structured {
            // A mounted structured preview renders as first-class preview
            // content: info header on top (same `i` toggle and layout as
            // the terminal previews), the streaming transcript below, and
            // the drag-select machinery pointed at the painted rows.
            #[cfg(feature = "serve")]
            {
                let selected_id = self.selected_session.clone();
                let mounted_matches = self
                    .structured_preview
                    .as_ref()
                    .zip(selected_id.as_deref())
                    .is_some_and(|(v, id)| v.session_id() == id);
                if mounted_matches {
                    // Take/put-back so the view's `&mut` render can't
                    // fight the instance lookup's shared borrow of self.
                    let mut view = self.structured_preview.take();
                    let inst = selected_id.as_deref().and_then(|id| self.get_instance(id));
                    let layout = preview::PreviewLayout::compute(
                        inner,
                        compact,
                        self.show_preview_info,
                        inst.map(preview::agent_info_height).unwrap_or(0),
                    );
                    if let (Some(info_area), Some(inst)) = (layout.info, inst) {
                        preview::Preview::render_info(
                            frame,
                            info_area,
                            inst,
                            theme,
                            self.idle_decay_window,
                        );
                    }
                    // No ` Output ` banner row: the transcript block has
                    // its own titled border, so the banner slot stays a
                    // blank separator under the header.
                    let geometry = view
                        .as_mut()
                        .and_then(|v| v.render(frame, layout.output, theme));
                    self.structured_preview = view;
                    self.preview_pane_area = layout.output;
                    if let Some(g) = geometry {
                        self.preview_visible_rows = g.text_area.height as usize;
                        self.preview_text_view = crate::tui::home::PreviewTextView {
                            pane: g.text_area,
                            first_line: g.first_line,
                            total_lines: g.total_lines,
                        };
                    }
                    paint_chat_envelope_highlights(
                        frame.buffer_mut(),
                        self.preview_text_view.pane,
                        theme,
                    );
                    self.paint_preview_selection(frame, theme);
                    return;
                }
                if self.structured_preview_pending {
                    // A mount is underway (or about to start): render a
                    // quiet beat instead of the wordy "press Enter" page,
                    // which otherwise flashes on every selection.
                    let para = Paragraph::new(Line::from(Span::styled(
                        "…",
                        Style::default().fg(theme.dimmed),
                    )))
                    .alignment(Alignment::Center);
                    frame.render_widget(para, inner);
                    return;
                }
            }
            self.render_structured_preview(frame, inner, theme);
            self.paint_preview_selection(frame, theme);
            return;
        }

        match self.view_mode {
            ViewMode::Structured => {
                // Check if selected session is being created (show hook progress)
                let is_creating = self
                    .selected_session
                    .as_ref()
                    .and_then(|id| self.get_instance(id))
                    .is_some_and(|inst| inst.status == Status::Creating);

                if is_creating {
                    self.render_creating_preview(frame, inner, theme);
                } else {
                    // Size the tmux pane + cache to the SAME output rect the
                    // renderer paints into, via the one `PreviewLayout::compute`
                    // that `render_with_cache` also uses. `layout.output` already
                    // accounts for the info header and the ` Output ` banner row
                    // (or claims the full `inner` when the header is hidden /
                    // compact), so `output.height` is the exact visible body. No
                    // second banner subtraction here, no parallel split to drift.
                    let pane_area = self
                        .selected_session
                        .as_ref()
                        .and_then(|id| self.get_instance(id))
                        .map(|inst| {
                            preview::PreviewLayout::compute(
                                inner,
                                compact,
                                self.show_preview_info,
                                preview::agent_info_height(inst),
                            )
                            .output
                        })
                        .unwrap_or(inner);
                    self.preview_pane_area = pane_area;
                    self.preview_visible_rows = pane_area.height as usize;
                    // Refresh the raw `content` cache, then ensure the
                    // parsed `Text<'static>` cache reflects it. Doing
                    // the parse here (under `&mut self.preview_cache`)
                    // means subsequent shared borrows on
                    // `parsed_text` and on `self.get_instance` can
                    // coexist in the actual render call.
                    let selected_status = self
                        .selected_session
                        .as_deref()
                        .and_then(|id| self.get_instance(id))
                        .map(|inst| inst.status);
                    let cap_start = Instant::now();
                    self.refresh_preview_cache_if_needed(pane_area.width, pane_area.height);
                    if selected_status == Some(Status::Starting)
                        && (self.preview_cache.session_id.as_deref()
                            != self.selected_session.as_deref()
                            || !crate::session::snapshots::has_visible_content(
                                &self.preview_cache.content,
                            ))
                    {
                        if let Some(id) = self.selected_session.clone() {
                            let _ = self
                                .ensure_snapshot_loaded(&id, (pane_area.width, pane_area.height));
                        }
                    }
                    self.preview_timings.capture = cap_start.elapsed();
                    let parse_start = Instant::now();
                    self.preview_cache.ensure_parsed();
                    self.preview_timings.parse = parse_start.elapsed();
                    let total_lines = self
                        .preview_cache
                        .parsed_text
                        .as_ref()
                        .map_or(0, |t| t.lines.len());
                    let snapshot_badge = if self.preview_cache.is_snapshot
                        && self.preview_cache.session_id.as_deref()
                            == self.selected_session.as_deref()
                        && self.preview_cache.parsed_text.is_some()
                    {
                        match selected_status {
                            Some(Status::Starting) => Some(preview::STARTING_SNAPSHOT_BADGE),
                            _ => None,
                        }
                    } else {
                        None
                    };
                    if snapshot_badge.is_some() {
                        let (body_area, _) = preview::snapshot_pill_split(pane_area);
                        self.preview_visible_rows = body_area.height as usize;
                        self.set_preview_text_view(body_area, total_lines);
                    } else {
                        self.set_preview_text_view(pane_area, total_lines);
                    }

                    if let Some(id) = self.selected_session.as_deref() {
                        if let Some(inst) = self.get_instance(id) {
                            if let Some(badge) = snapshot_badge {
                                preview::render_snapshot_preview(
                                    frame,
                                    inner,
                                    inst,
                                    CachedPreview::from_text(
                                        self.preview_cache.parsed_text.as_ref(),
                                    ),
                                    self.preview_scroll_offset,
                                    badge,
                                    theme,
                                    self.idle_decay_window,
                                    compact,
                                    self.show_preview_info,
                                );
                            } else {
                                Preview::render_with_cache(
                                    frame,
                                    inner,
                                    inst,
                                    CachedPreview::from_text(
                                        self.preview_cache.parsed_text.as_ref(),
                                    ),
                                    self.preview_scroll_offset,
                                    theme,
                                    self.idle_decay_window,
                                    compact,
                                    self.show_preview_info,
                                );
                            }
                        }
                    } else {
                        self.render_empty_preview(
                            frame,
                            inner,
                            "Select a session to preview",
                            theme,
                        );
                    }
                }
            }
            ViewMode::Terminal => {
                // Clone id early to avoid borrow conflicts
                let selected_id = self.selected_session.clone();

                if let Some(id) = selected_id {
                    // Determine which terminal to preview based on mode
                    let terminal_mode = if let Some(inst) = self.get_instance(&id) {
                        if inst.is_sandboxed() {
                            self.get_terminal_mode(&id)
                        } else {
                            TerminalMode::Host
                        }
                    } else {
                        TerminalMode::Host
                    };

                    // Compute the output sub-rect symmetric with Agent
                    // view: when the info header is visible we strip the
                    // header rows + one banner row off `inner`, so the
                    // tmux pane resizes match what the user actually
                    // sees. Without this, live-send against a terminal
                    // pane sizes tmux to `inner.height` while only
                    // `inner.height - info_h - 1` rows are visible, and
                    // the top of the shell output gets clipped on every
                    // frame.
                    // Same single-source split as the Agent branch: the tmux
                    // pane is sized to `PreviewLayout::compute(..).output`, which
                    // `render_terminal_preview` also paints into.
                    let pane_area = self
                        .get_instance(&id)
                        .map(|inst| {
                            preview::PreviewLayout::compute(
                                inner,
                                compact,
                                self.show_preview_info,
                                preview::terminal_info_height(inst),
                            )
                            .output
                        })
                        .unwrap_or(inner);
                    self.preview_pane_area = pane_area;
                    self.preview_visible_rows = pane_area.height as usize;

                    // Refresh the appropriate cache, then warm the
                    // matching `parsed_text` so the render call below
                    // can read it via a shared borrow alongside
                    // `get_instance`.
                    match terminal_mode {
                        TerminalMode::Container => {
                            self.refresh_container_terminal_preview_cache_if_needed(
                                pane_area.width,
                                pane_area.height,
                            );
                            self.container_terminal_preview_cache.ensure_parsed();
                        }
                        TerminalMode::Host => {
                            self.refresh_terminal_preview_cache_if_needed(
                                pane_area.width,
                                pane_area.height,
                            );
                            self.terminal_preview_cache.ensure_parsed();
                        }
                    }
                    let total_lines = match terminal_mode {
                        TerminalMode::Container => &self.container_terminal_preview_cache,
                        TerminalMode::Host => &self.terminal_preview_cache,
                    }
                    .parsed_text
                    .as_ref()
                    .map_or(0, |t| t.lines.len());
                    self.set_preview_text_view(pane_area, total_lines);

                    // Now borrow instance for rendering
                    if let Some(inst) = self.get_instance(&id) {
                        let (terminal_running, preview_text) = match terminal_mode {
                            TerminalMode::Container => {
                                let running = inst
                                    .container_terminal_tmux_session()
                                    .map(|s| s.exists())
                                    .unwrap_or(false);
                                (
                                    running,
                                    self.container_terminal_preview_cache.parsed_text.as_ref(),
                                )
                            }
                            TerminalMode::Host => {
                                let running = inst
                                    .terminal_tmux_session()
                                    .map(|s| s.exists())
                                    .unwrap_or(false);
                                (running, self.terminal_preview_cache.parsed_text.as_ref())
                            }
                        };

                        Preview::render_terminal_preview(
                            frame,
                            inner,
                            inst,
                            terminal_running,
                            CachedPreview::from_text(preview_text),
                            self.preview_scroll_offset,
                            theme,
                            compact,
                            self.show_preview_info,
                        );
                    }
                } else {
                    self.render_empty_preview(
                        frame,
                        inner,
                        "Select a session to preview terminal",
                        theme,
                    );
                }
            }
            ViewMode::Tool(ref tool_name) => {
                let tool_name = tool_name.clone();
                let selected_id = self.selected_session.clone();

                if let Some(id) = selected_id {
                    // Same single-source split as the Agent branch: the tmux
                    // pane is sized to `PreviewLayout::compute(..).output`, which
                    // `render_terminal_preview` also paints into.
                    let pane_area = self
                        .get_instance(&id)
                        .map(|inst| {
                            preview::PreviewLayout::compute(
                                inner,
                                compact,
                                self.show_preview_info,
                                preview::terminal_info_height(inst),
                            )
                            .output
                        })
                        .unwrap_or(inner);
                    self.preview_pane_area = pane_area;
                    self.preview_visible_rows = pane_area.height as usize;

                    self.refresh_tool_preview_cache_if_needed(
                        pane_area.width,
                        pane_area.height,
                        &tool_name,
                    );
                    self.tool_preview_cache.ensure_parsed();
                    let total_lines = self
                        .tool_preview_cache
                        .parsed_text
                        .as_ref()
                        .map_or(0, |t| t.lines.len());
                    self.set_preview_text_view(pane_area, total_lines);

                    if let Some(inst) = self.get_instance(&id) {
                        let tool_session =
                            crate::tmux::ToolSession::new(&inst.id, &inst.title, &tool_name);
                        let tool_running = tool_session.exists() && !tool_session.is_pane_dead();

                        Preview::render_terminal_preview(
                            frame,
                            inner,
                            inst,
                            tool_running,
                            CachedPreview::from_text(self.tool_preview_cache.parsed_text.as_ref()),
                            self.preview_scroll_offset,
                            theme,
                            compact,
                            self.show_preview_info,
                        );
                    }
                } else {
                    self.render_empty_preview(
                        frame,
                        inner,
                        "Select a session to preview tool",
                        theme,
                    );
                }
            }
        }

        // In live-send mode, place a real terminal cursor over the preview at
        // the target pane's cursor cell. `capture-pane` carries only cell text
        // (plus SGR color), not the cursor, so without this the
        // "feels-attached" preview shows no cursor for programs that rely on
        // the hardware cursor (shells, codex, anything using DECTCEM) even
        // though a direct tmux attach would. Programs that paint their own
        // caret into the cells (e.g. Claude Code's reverse-video block) hide
        // the hardware cursor, so `cursor_flag` is 0 and this paints nothing
        // over them, avoiding a double cursor.
        if let Some(pos) = self.live_preview_cursor_pos() {
            frame.set_cursor_position(pos);
        }

        // Highlight clickable media file paths (images, PDFs, videos) in the
        // visible chat rows with Kanagawa blue + underline so users immediately
        // see what can be clicked to open the docked Kitty split preview.
        self.paint_clickable_media_links(frame, theme);

        // Highlight `[gato chat ...]` envelopes and reply command affordances
        // directly on rendered cells (works for local tmux, remote SSH, and
        // tool previews with zero disk/fs/tmux I/O).
        paint_chat_envelope_highlights(frame.buffer_mut(), self.preview_text_view.pane, theme);

        // Selection highlight goes last so it sits on top of whatever
        // the active ViewMode painted into the inner area. The handlers
        // only populate `preview_selection` while a drag is live or a
        // finalized highlight is showing, so this branch is a no-op
        // otherwise.
        self.paint_preview_selection(frame, theme);
    }

    fn paint_clickable_media_links(&mut self, frame: &mut Frame, theme: &Theme) {
        let view = self.preview_text_view;
        if view.total_lines == 0 || view.pane.width == 0 || view.pane.height == 0 {
            return;
        }
        let Some(inst) = self
            .selected_session
            .as_deref()
            .and_then(|id| self.get_instance(id))
        else {
            return;
        };
        // Remote SSH sessions point at a remote filesystem path; never stat
        // local files against a remote `project_path` on the 60fps render loop.
        if inst.is_ssh() {
            return;
        }
        let session_id = inst.id.as_str();
        let project_path = inst.project_path.as_str();

        #[cfg(feature = "serve")]
        let structured_meta = matches!(self.view_mode, ViewMode::Structured)
            .then(|| {
                self.structured_preview
                    .as_ref()
                    .filter(|v| v.session_id() == session_id)
                    .map(|v| v.wrapped_cache_meta(view.pane.width))
            })
            .flatten();
        #[cfg(not(feature = "serve"))]
        let structured_meta: Option<(u64, usize)> = None;

        let (cache_generation, parsed_ptr, parsed_len, max_rows, structured_hash) =
            if let Some((gen, total_lines)) = structured_meta {
                let max_rows =
                    (view.pane.height as usize).min(total_lines.saturating_sub(view.first_line));
                (gen, 0usize, total_lines, max_rows, Some(gen))
            } else {
                let cache = self.active_preview_cache();
                let Some(text) = cache.parsed_text.as_ref() else {
                    return;
                };
                let max_rows = (view.pane.height as usize)
                    .min(text.lines.len().saturating_sub(view.first_line));
                (
                    cache.generation,
                    text.lines.as_ptr() as usize,
                    text.lines.len(),
                    max_rows,
                    None,
                )
            };

        // Zero-allocation cache-hit check on the steady-state 60fps path.
        let cache_hit = self.media_link_cache.key.as_ref().is_some_and(|k| {
            k.session_id == session_id
                && k.project_path == project_path
                && k.view_mode == self.view_mode
                && k.cache_generation == cache_generation
                && k.parsed_ptr == parsed_ptr
                && k.parsed_len == parsed_len
                && k.first_line == view.first_line
                && k.max_rows == max_rows
                && k.structured_hash == structured_hash
        }) && self
            .media_link_cache
            .cached_at
            .is_some_and(|t| t.elapsed() < super::MEDIA_LINKS_CACHE_TTL);

        if !cache_hit {
            let cache_key = super::MediaLinkCacheKey {
                session_id: session_id.to_string(),
                project_path: project_path.to_string(),
                view_mode: self.view_mode.clone(),
                cache_generation,
                parsed_ptr,
                parsed_len,
                first_line: view.first_line,
                max_rows,
                structured_hash,
            };
            let root = std::path::Path::new(&cache_key.project_path);
            let mut computed = std::mem::take(&mut self.media_link_cache.spans);
            computed.clear();
            let mut plain = String::new();
            let mut scan_line = |rel_row: usize, line: &ratatui::text::Line<'_>| {
                if !line.spans.iter().any(|s| s.content.contains('.')) {
                    return;
                }
                plain.clear();
                for s in &line.spans {
                    plain.push_str(s.content.as_ref());
                }
                for (start_col, end_col) in
                    crate::tui::media_preview::extract_media_token_col_spans(&plain, root)
                {
                    computed.push((rel_row, start_col, end_col));
                }
            };
            #[cfg(feature = "serve")]
            if structured_meta.is_some() {
                if let Some(sv) = self.structured_preview.as_ref() {
                    sv.for_each_wrapped_line(
                        view.pane.width,
                        view.first_line,
                        view.first_line.saturating_add(max_rows),
                        |abs_idx, line| scan_line(abs_idx - view.first_line, line),
                    );
                }
            } else if let Some(lines) = self.active_preview_cache().parsed_text.as_ref() {
                for rel_row in 0..max_rows {
                    let Some(line) = lines.lines.get(view.first_line + rel_row) else {
                        break;
                    };
                    scan_line(rel_row, line);
                }
            }
            #[cfg(not(feature = "serve"))]
            if let Some(lines) = self.active_preview_cache().parsed_text.as_ref() {
                for rel_row in 0..max_rows {
                    let Some(line) = lines.lines.get(view.first_line + rel_row) else {
                        break;
                    };
                    scan_line(rel_row, line);
                }
            }
            self.media_link_cache.key = Some(cache_key);
            self.media_link_cache.cached_at = Some(Instant::now());
            self.media_link_cache.spans = computed;
        }

        if self.media_link_cache.spans.is_empty() {
            return;
        }
        let buf = frame.buffer_mut();
        let buf_area = buf.area;
        for &(rel_row, start_col, end_col) in &self.media_link_cache.spans {
            if rel_row >= view.pane.height as usize {
                continue;
            }
            let screen_y = view.pane.y.saturating_add(rel_row as u16);
            let s = start_col.min(view.pane.width as usize);
            let e = end_col.min(view.pane.width as usize);
            for col_off in s..e {
                let screen_x = view.pane.x.saturating_add(col_off as u16);
                if !buf_area.contains(Position::from((screen_x, screen_y))) {
                    continue;
                }
                let cell = &mut buf[(screen_x, screen_y)];
                cell.set_fg(theme.accent);
                cell.modifier.insert(Modifier::UNDERLINED);
            }
        }
    }

    /// Where to paint the live-send cursor this frame, or `None` to paint no
    /// cursor. Maps the agent pane's `(cursor_x, cursor_y)` (counted from the
    /// top of the visible screen) onto the preview's output rect.
    ///
    /// Only fires while live-send is active, the preview is at the live tail,
    /// and no preview selection is visible. Over scrolled-back history the
    /// cursor would land on the wrong row; over a selection its independent
    /// terminal blink would flash through the otherwise stable highlight.
    /// The capture worker now
    /// publishes a cursor for every previewed pane (the wheel forward reads its
    /// mode flags), so this gates on `live_send` to keep painting confined to
    /// the driven pane, and on `position_reliable` (false while the pane
    /// scrolled mid-capture) to avoid painting on a row the cursor no longer
    /// indexes.
    fn live_preview_cursor_pos(&self) -> Option<Position> {
        if self.has_non_live_send_overlay()
            || !live_preview_cursor_enabled(
                self.live_send.is_some(),
                self.preview_scroll_offset,
                self.preview_selection.is_some(),
            )
        {
            return None;
        }
        let cursor = self.preview_capture_worker.as_ref()?.current_cursor()?;
        if !cursor.position_reliable {
            return None;
        }
        // `total_lines` is the parsed line count of the capture painted this
        // frame (set by `set_preview_text_view` right before this), matching
        // what the renderer fed to `compute_scroll`, so the cursor anchors the
        // same way the text did.
        map_live_preview_cursor(
            self.preview_pane_area,
            self.preview_visible_rows,
            self.preview_text_view.total_lines,
            cursor,
        )
    }

    /// Apply the drag-select highlight to cells inside the preview
    /// pane. Style is reversed (bg/fg swap) for AA-friendly contrast
    /// against arbitrary agent output, mirroring how most terminal
    /// emulators render their own native selections.
    ///
    /// Walks the frame buffer rather than re-rendering, so the
    /// underlying preview pane keeps its existing styles (colored
    /// diff text, syntax highlighting from the agent) — only the
    /// bg/fg pair swaps. Cells outside the buffer area are skipped
    /// rather than treated as an error: a terminal resize during a
    /// drag can leave a stale extent off-screen for one frame.
    fn paint_preview_selection(&mut self, frame: &mut Frame, theme: &Theme) {
        let Some(sel) = self.preview_selection else {
            return;
        };
        let view = self.preview_text_view;
        let pane = view.pane;
        // Screen rects for the visible slice of the selection. A selection
        // that has scrolled partly (or wholly) off screen only paints the
        // rows still in view; the copy still spans the full range.
        let segments = sel.screen_flow_rects(view);
        // Capture the selected text only on the first render that follows
        // a finalized drag; subsequent renders just keep painting the
        // highlight. Unlike the old cell-from-buffer read, the copy now
        // comes from the parsed scrollback cache, so it includes lines
        // that scrolled out of view.
        let capture = self.preview_copy_pending;
        if capture {
            self.preview_copy_pending = false;
            self.preview_copy_text = self.extract_preview_selection_text();
        }
        if segments.is_empty() {
            return;
        }
        let buf = frame.buffer_mut();
        let buf_area = buf.area;
        // After release the highlight darkens slightly so the user
        // can tell "selection finalized + copied" apart from "still
        // dragging". A non-finalized in-progress drag uses the
        // brighter selection-style swatch.
        let bg = if sel.finalized {
            theme.selection
        } else {
            theme.session_selection
        };
        for segment in segments {
            let clipped = segment.intersection(pane);
            if clipped.width == 0 || clipped.height == 0 {
                continue;
            }
            for row in clipped.y..clipped.bottom() {
                for col in clipped.x..clipped.right() {
                    if !buf_area.contains(Position::from((col, row))) {
                        continue;
                    }
                    let cell = &mut buf[(col, row)];
                    // Force a stable, high-contrast style so ANSI-painted
                    // agent output stays readable without blinking through
                    // the selection overlay.
                    apply_preview_selection_style(cell, theme.text, bg);
                }
            }
        }
    }

    /// Render a centered Kanagawa preview card, automatically placing the
    /// high-res Kitty Graphics Kanagawa Great-Wave × Gato hero banner above
    /// `card_lines` whenever Kitty Graphics is active and the pane has room.
    fn render_hero_card(
        &mut self,
        frame: &mut Frame,
        area: Rect,
        card_lines: Vec<Line<'static>>,
        theme: &Theme,
        wrap: bool,
    ) {
        if area.width == 0 || area.height == 0 {
            return;
        }
        let hero_cols = crate::tui::agent_icons::KITTY_BRAND_HERO_COLS;
        let hero_rows = crate::tui::agent_icons::KITTY_BRAND_HERO_ROWS;
        let show_hero = self.kitty_icons_enabled
            && area.width >= hero_cols
            && area.height >= hero_rows.saturating_add(card_lines.len() as u16 + 2);

        let mut lines: Vec<Line<'static>> = Vec::with_capacity(
            card_lines.len() + if show_hero { hero_rows as usize + 1 } else { 0 },
        );
        if show_hero {
            for _ in 0..hero_rows {
                lines.push(Line::from(""));
            }
            lines.push(Line::from(""));
        }
        lines.extend(card_lines);

        let target = centered_placeholder_area(area, lines.len());
        if show_hero {
            let hero_x = area
                .x
                .saturating_add(area.width.saturating_sub(hero_cols) / 2);
            self.agent_icon_slots
                .push(crate::tui::agent_icons::AgentIconSlot::brand_hero(
                    hero_x, target.y,
                ));
        }
        let mut para = Paragraph::new(lines)
            .alignment(Alignment::Center)
            .style(Style::default().bg(theme.background));
        if wrap {
            para = para.wrap(Wrap { trim: false });
        }
        frame.render_widget(para, target);
    }

    /// Centered Gato empty-state card rendered when no session is selected.
    /// Places the crisp Kitty Graphics Kanagawa Great-Wave × Gato hero banner
    /// above the wordmark when Kitty is active, falling back to clean Kanagawa
    /// typography otherwise.
    fn render_empty_preview(
        &mut self,
        frame: &mut Frame,
        area: Rect,
        subtitle: &'static str,
        theme: &Theme,
    ) {
        let keycap = Style::default()
            .fg(theme.help_key)
            .bg(theme.keycap_bg())
            .bold();
        let card_lines = vec![
            Line::from(Span::styled(
                "Gato — Wizard Rico's Command Center",
                Style::default().fg(theme.title).bold(),
            )),
            Line::from(Span::styled(
                "┄┄┄┄┄┄┄┄┄┄┄┄┄┄┄┄┄┄┄┄┄┄┄┄┄┄┄┄┄┄┄┄┄┄",
                Style::default().fg(theme.chrome_border()),
            )),
            Line::from(""),
            Line::from(Span::styled(
                subtitle,
                Style::default().fg(theme.secondary_text()),
            )),
            Line::from(""),
            Line::from(vec![
                Span::styled(" n ", keycap),
                Span::styled(" New Agent", Style::default().fg(theme.dimmed)),
                Span::styled("   ", Style::default()),
                Span::styled(" b ", keycap),
                Span::styled(" Park", Style::default().fg(theme.dimmed)),
                Span::styled("   ", Style::default()),
                Span::styled(" M ", keycap),
                Span::styled(" Media", Style::default().fg(theme.dimmed)),
                Span::styled("   ", Style::default()),
                Span::styled(" ? ", keycap),
                Span::styled(" Help", Style::default().fg(theme.dimmed)),
            ]),
        ];
        self.render_hero_card(frame, area, card_lines, theme, false);
    }

    fn render_creating_preview(&self, frame: &mut Frame, area: Rect, theme: &Theme) {
        let selected_id = match &self.selected_session {
            Some(id) => id.clone(),
            None => return,
        };

        let inst = match self.get_instance(&selected_id) {
            Some(inst) => inst,
            None => return,
        };

        let spinner = spinners::orbit()
            .set_interval(Duration::from_millis(400))
            .current_frame();

        // Info section (3 lines) + separator + hook output
        let info_height: u16 = 4;
        let chunks = Layout::default()
            .direction(Direction::Vertical)
            .constraints([Constraint::Length(info_height), Constraint::Min(1)])
            .split(area);

        // Info lines
        let info_lines = vec![
            Line::from(vec![
                Span::styled("Title:   ", Style::default().fg(theme.dimmed)),
                Span::styled(&inst.title, Style::default().fg(theme.text).bold()),
            ]),
            Line::from(vec![
                Span::styled("Path:    ", Style::default().fg(theme.dimmed)),
                Span::styled(
                    &inst.project_path,
                    Style::default().fg(theme.secondary_text()),
                ),
            ]),
            Line::from(vec![
                Span::styled("Status:  ", Style::default().fg(theme.dimmed)),
                Span::styled(
                    format!("{} Creating...", spinner),
                    Style::default().fg(theme.accent).bold(),
                ),
            ]),
            Line::from(""),
        ];
        frame.render_widget(Paragraph::new(info_lines), chunks[0]);

        // Hook output section
        let block = Block::default()
            .borders(Borders::TOP)
            .border_style(Style::default().fg(theme.chrome_border()))
            .title(" Hook Output ")
            .title_style(Style::default().fg(theme.hint));

        let inner = block.inner(chunks[1]);
        frame.render_widget(block, chunks[1]);

        let progress = self.creating_hook_progress.get(&selected_id);
        let inner_height = inner.height as usize;

        if let Some(progress) = progress {
            let mut lines: Vec<Line> = Vec::new();

            // Current hook command
            if let Some(ref cmd) = progress.current_hook {
                lines.push(Line::from(vec![
                    Span::styled(
                        format!(" {} ", spinner),
                        Style::default().fg(theme.accent).bold(),
                    ),
                    Span::styled(cmd.as_str(), Style::default().fg(theme.text)),
                ]));
            } else {
                lines.push(Line::from(Span::styled(
                    format!(" {} Preparing...", spinner),
                    Style::default().fg(theme.dimmed),
                )));
            }

            // Show the last N lines of output that fit
            let max_output = inner_height.saturating_sub(3);
            let start = progress.hook_output.len().saturating_sub(max_output);
            for line in &progress.hook_output[start..] {
                lines.push(Line::from(Span::styled(
                    format!("  {}", line),
                    Style::default().fg(theme.dimmed),
                )));
            }

            // Pad and add cancel hint
            let used = lines.len();
            let available = inner_height.saturating_sub(1);
            for _ in used..available {
                lines.push(Line::from(""));
            }
            lines.push(Line::from(vec![
                Span::styled(" Press ", Style::default().fg(theme.dimmed)),
                Span::styled("Ctrl+C", Style::default().fg(theme.help_key).bold()),
                Span::styled(" to cancel", Style::default().fg(theme.dimmed)),
            ]));

            frame.render_widget(Paragraph::new(lines), inner);
        } else {
            let hint = Paragraph::new(format!(" {} Setting up session...", spinner))
                .style(Style::default().fg(theme.dimmed));
            frame.render_widget(hint, inner);
        }
    }

    /// Calm placeholder shown in the preview pane when the selected session is
    /// archived. Archiving kills the pane, so the normal capture path would
    /// render an empty body ("No output available"); this explains the state
    /// instead and points at `z` to bring the row back to the active list.
    fn render_archived_preview(&mut self, frame: &mut Frame, area: Rect, theme: &Theme) {
        let inst = self
            .selected_session
            .as_ref()
            .and_then(|id| self.get_instance(id));
        let title = inst.map(|i| i.title.clone()).unwrap_or_default();

        // A permanent delete in flight is a live operation on this row; say
        // so instead of the parked placeholder (whose unarchive hint would
        // race the purge).
        if inst.is_some_and(|i| i.status == Status::Deleting) {
            self.render_shelf_deleting_preview(frame, area, theme, &title);
            return;
        }

        let key = if self.strict_hotkeys { "Z" } else { "z" };
        let parked = if title.is_empty() {
            "This session is parked. Its agent was stopped.".to_string()
        } else {
            format!("\"{}\" is parked. Its agent was stopped.", title)
        };
        let mut lines = vec![
            Line::from(vec![
                Span::styled(
                    format!("{} ", ICON_ARCHIVED_SECTION),
                    Style::default().fg(theme.hint),
                ),
                Span::styled("Archived", Style::default().fg(theme.title).bold()),
            ]),
            Line::from(Span::styled(
                "┄┄┄┄┄┄┄┄┄┄",
                Style::default().fg(theme.chrome_border()),
            )),
            Line::from(""),
            Line::from(Span::styled(
                parked,
                Style::default().fg(theme.secondary_text()),
            )),
        ];
        push_shelf_error_lines(&mut lines, inst, theme);
        lines.push(Line::from(""));
        lines.push(Line::from(vec![
            Span::styled("Press ", Style::default().fg(theme.dimmed)),
            Span::styled(
                format!(" {key} "),
                Style::default()
                    .fg(theme.help_key)
                    .bg(theme.keycap_bg())
                    .bold(),
            ),
            Span::styled(" to unarchive it.", Style::default().fg(theme.dimmed)),
        ]));
        self.render_hero_card(frame, area, lines, theme, true);
    }

    /// Shared "Deleting" takeover for the archived/trashed placeholders while
    /// a permanent delete runs on the deletion worker. No restore/delete
    /// hints: acting on the row would race the in-flight purge.
    fn render_shelf_deleting_preview(
        &self,
        frame: &mut Frame,
        area: Rect,
        theme: &Theme,
        title: &str,
    ) {
        let body = if title.is_empty() {
            "This session is being permanently deleted.".to_string()
        } else {
            format!("\"{}\" is being permanently deleted.", title)
        };
        let lines = vec![
            Line::from(Span::styled(
                "Deleting",
                Style::default().fg(theme.waiting).bold(),
            )),
            Line::from(Span::styled(
                "┄┄┄┄┄┄┄┄┄┄",
                Style::default().fg(theme.chrome_border()),
            )),
            Line::from(""),
            Line::from(Span::styled(
                body,
                Style::default().fg(theme.secondary_text()),
            )),
        ];
        let target = centered_placeholder_area(area, lines.len());
        let para = Paragraph::new(lines)
            .alignment(Alignment::Center)
            .wrap(Wrap { trim: false });
        frame.render_widget(para, target);
    }

    /// Calm placeholder shown when the selected session is in the trash. Its
    /// agent was stopped on trash but its transcript and workspace are kept;
    /// it can be restored or permanently purged from here.
    fn render_trashed_preview(&mut self, frame: &mut Frame, area: Rect, theme: &Theme) {
        let inst = self
            .selected_session
            .as_ref()
            .and_then(|id| self.get_instance(id));
        let title = inst.map(|i| i.title.clone()).unwrap_or_default();

        // See `render_archived_preview`: an in-flight permanent delete takes
        // over the placeholder.
        if inst.is_some_and(|i| i.status == Status::Deleting) {
            self.render_shelf_deleting_preview(frame, area, theme, &title);
            return;
        }

        let body = if title.is_empty() {
            "This session is in the trash. Its agent was stopped; its transcript and workspace are kept.".to_string()
        } else {
            format!(
                "\"{}\" is in the trash. Its agent was stopped; its transcript and workspace are kept.",
                title
            )
        };
        let restore_key = if self.strict_hotkeys { "Z" } else { "z" };
        // The permanent-delete keybind is blocked in Terminal view (it routes
        // to a "Cannot delete terminal" dialog), so only advertise it in
        // Structured view. Restore works in either. See #2489.
        let hint = if self.view_mode == ViewMode::Terminal {
            Line::from(vec![
                Span::styled("Press ", Style::default().fg(theme.dimmed)),
                Span::styled(
                    format!(" {restore_key} "),
                    Style::default()
                        .fg(theme.help_key)
                        .bg(theme.keycap_bg())
                        .bold(),
                ),
                Span::styled(" to restore.", Style::default().fg(theme.dimmed)),
            ])
        } else {
            let del_key = if self.strict_hotkeys { "D" } else { "d" };
            Line::from(vec![
                Span::styled("Press ", Style::default().fg(theme.dimmed)),
                Span::styled(
                    format!(" {restore_key} "),
                    Style::default()
                        .fg(theme.help_key)
                        .bg(theme.keycap_bg())
                        .bold(),
                ),
                Span::styled(" to restore, or ", Style::default().fg(theme.dimmed)),
                Span::styled(
                    format!(" {del_key} "),
                    Style::default()
                        .fg(theme.error)
                        .bg(theme.keycap_bg())
                        .bold(),
                ),
                Span::styled(" to delete permanently.", Style::default().fg(theme.dimmed)),
            ])
        };
        let mut lines = vec![
            Line::from(vec![
                Span::styled(
                    format!("{} ", ICON_TRASH_SECTION),
                    Style::default().fg(theme.hint),
                ),
                Span::styled("Trash", Style::default().fg(theme.title).bold()),
            ]),
            Line::from(Span::styled(
                "┄┄┄┄┄┄┄┄┄┄",
                Style::default().fg(theme.chrome_border()),
            )),
            Line::from(""),
            Line::from(Span::styled(
                body,
                Style::default().fg(theme.secondary_text()),
            )),
        ];
        push_shelf_error_lines(&mut lines, inst, theme);
        lines.push(Line::from(""));
        lines.push(hint);
        self.render_hero_card(frame, area, lines, theme, true);
    }

    /// Stopped-session preview: when a persisted last-screen ANSI snapshot
    /// exists on disk (`<app_dir>/snapshots/<id>.ansi`), immediately render the
    /// user's last conversation screen with a calm `"Last screen · Enter to
    /// resume conversation"` pill. Falls back to the calm hero card when no
    /// snapshot has been captured yet.
    fn render_stopped_preview(
        &mut self,
        frame: &mut Frame,
        area: Rect,
        theme: &Theme,
        compact: bool,
    ) {
        if let Some(id) = self.selected_session.clone() {
            let pane_area = self
                .get_instance(&id)
                .map(|inst| {
                    preview::PreviewLayout::compute(
                        area,
                        compact,
                        self.show_preview_info,
                        preview::agent_info_height(inst),
                    )
                    .output
                })
                .unwrap_or(area);
            self.preview_pane_area = pane_area;
            if self.ensure_snapshot_loaded(&id, (pane_area.width, pane_area.height)) {
                self.preview_cache.ensure_parsed();
                if self.preview_cache.parsed_text.is_some() {
                    let total_lines = self
                        .preview_cache
                        .parsed_text
                        .as_ref()
                        .map_or(0, |t| t.lines.len());
                    let (body_area, _) = preview::snapshot_pill_split(pane_area);
                    self.preview_visible_rows = body_area.height as usize;
                    self.set_preview_text_view(body_area, total_lines);
                    if let Some(inst) = self.get_instance(&id) {
                        preview::render_snapshot_preview(
                            frame,
                            area,
                            inst,
                            CachedPreview::from_text(self.preview_cache.parsed_text.as_ref()),
                            self.preview_scroll_offset,
                            preview::STOPPED_SNAPSHOT_BADGE,
                            theme,
                            self.idle_decay_window,
                            compact,
                            self.show_preview_info,
                        );
                        return;
                    }
                }
            }
        }
        let lines = vec![
            Line::from(Span::styled(
                "Stopped",
                Style::default().fg(theme.title).bold(),
            )),
            Line::from(Span::styled(
                "┄┄┄┄┄┄┄┄┄┄",
                Style::default().fg(theme.chrome_border()),
            )),
            Line::from(""),
            Line::from(Span::styled(
                "This session isn't running.",
                Style::default().fg(theme.secondary_text()),
            )),
            Line::from(""),
            Line::from(vec![
                Span::styled("Press ", Style::default().fg(theme.dimmed)),
                Span::styled(
                    " Enter ",
                    Style::default()
                        .fg(theme.help_key)
                        .bg(theme.keycap_bg())
                        .bold(),
                ),
                Span::styled(" to start it.", Style::default().fg(theme.dimmed)),
            ]),
        ];
        self.render_hero_card(frame, area, lines, theme, false);
    }

    /// Placeholder shown when the selected session renders as a structured
    /// view: it has no agent tmux pane to capture (the transcript lives in
    /// the `aoe serve` daemon), so explain how to open the real view rather
    /// than leaving the ` Output ` pane silently blank.
    fn render_structured_preview(&self, frame: &mut Frame, area: Rect, theme: &Theme) {
        let inst = self
            .selected_session
            .as_ref()
            .and_then(|id| self.get_instance(id));
        let title = inst.map(|i| i.title.clone()).unwrap_or_default();
        let agent = inst.and_then(|i| i.agent_name.clone());
        let body = {
            let name = if title.is_empty() {
                "This session".to_string()
            } else {
                format!("\"{title}\"")
            };
            match agent {
                Some(agent) => {
                    format!("{name} runs {agent} as a structured transcript, not a terminal pane.")
                }
                None => format!("{name} renders as a structured transcript, not a terminal pane."),
            }
        };
        let lines = vec![
            Line::from(Span::styled(
                "Structured view",
                Style::default().fg(theme.title).bold(),
            )),
            Line::from(Span::styled(
                "──────────",
                Style::default().fg(theme.chrome_border()),
            )),
            Line::from(""),
            Line::from(Span::styled(
                body,
                Style::default().fg(theme.secondary_text()),
            )),
            Line::from(""),
            Line::from(vec![
                Span::styled("Press ", Style::default().fg(theme.dimmed)),
                Span::styled("Enter", Style::default().fg(theme.help_key).bold()),
                Span::styled(
                    " to open it (offers to start a local `aoe serve` daemon if none is running).",
                    Style::default().fg(theme.dimmed),
                ),
            ]),
        ];
        let target = centered_placeholder_area(area, lines.len());
        let para = Paragraph::new(lines)
            .alignment(Alignment::Center)
            .wrap(Wrap { trim: false });
        frame.render_widget(para, target);
    }

    #[allow(dead_code)]
    fn render_status_bar(&mut self, frame: &mut Frame, area: Rect, theme: &Theme) {
        // Cleared each frame and only set when the badge is actually drawn, so
        // a stale rect can't make a footer click open tips when the badge is
        // hidden (live-send, nothing unseen, or no room).
        self.tips_badge_rect = None;
        // Live-send banner takes over the status bar so the user has an
        // always-visible reminder that keystrokes are being relayed to
        // the pane (and how to get out). Distinct color + bold so it
        // can't be confused with the regular footer. The scroll
        // indicator (only present when the user has scrolled back from
        // the live edge) sits between the title and the exit chord
        // hint so it gets noticed when there's something to notice.
        if let Some(state) = &self.live_send {
            let base_title = if state.title.is_empty() {
                "session"
            } else {
                state.title.as_str()
            };
            // Surface which pane keystrokes are landing on; the shared
            // formatter keeps this label in lockstep with the compose
            // dialog's title.
            let raw_title = live_send::format_target_label(base_title, &state.target);
            let destination =
                live_send_destination_label(&state.target, self.get_instance(&state.session_id));
            let chip = format!(" \u{25CF} {destination} ");
            // Sleek elevated Kanagawa pill for the live-send destination so the
            // active relay reads unmistakably without introducing neon contrast.
            let pill_bg = theme.pill_bg();
            let chip_dot_style = Style::default().fg(theme.running).bg(pill_bg).bold();
            let chip_style = Style::default().fg(theme.accent).bg(pill_bg).bold();
            let chip_spans = [
                Span::styled(" \u{25CF} ", chip_dot_style),
                Span::styled(format!("{destination} "), chip_style),
            ];

            // Ctrl+C in live mode is forwarded to the agent (not a quit); the
            // footer flashes a reminder for a few seconds after each press so
            // the user sees the keystroke landed on the agent (#2894). While
            // it shows, the scroll indicator and leader-menu hint step aside
            // to keep the row from overflowing on narrow terminals.
            let flash_ctrl_c = self.live_send_ctrl_c_flash_active();

            // Which-key menu: the leader is armed, so surface the live-send
            // commands the next key can pick instead of the normal exit
            // hint. This is the discoverability moment the issue asked for;
            // pressing the leader shows exactly what it does.
            if self.live_send_pending_leader {
                if let Some(leader) = state.leader {
                    let lead = live_send::display_chord(leader);
                    let sidebar_cmd = if self.sidebar_collapsed {
                        "b show sidebar"
                    } else {
                        "b hide sidebar"
                    };
                    let menu =
                        format!("  {lead}:  k palette \u{00b7} {sidebar_cmd} \u{00b7} q exit ");
                    let menu_budget = (area.width as usize)
                        .saturating_sub(unicode_width::UnicodeWidthStr::width(chip.as_str()));
                    let menu = truncate_to_width(&menu, menu_budget);
                    let spans = vec![
                        chip_spans[0].clone(),
                        chip_spans[1].clone(),
                        Span::styled(
                            menu,
                            Style::default()
                                .fg(theme.help_key)
                                .bg(theme.background)
                                .bold(),
                        ),
                    ];
                    frame.render_widget(
                        Paragraph::new(Line::from(spans))
                            .style(Style::default().bg(theme.background)),
                        area,
                    );
                    return;
                }
            }

            // The chord display is built from the user's configured
            // exit-chord list so the hint always shows what actually
            // exits live mode for this user. Empty list (impossible
            // under normal config — parse_chord_list falls back to
            // the default set) renders as "?" so the user notices
            // something's wrong rather than thinking the mode is
            // unescapable.
            let chord = if state.exit_chords.is_empty() {
                "?".to_string()
            } else {
                live_send::display_chord_list(&state.exit_chords)
            };
            let chord_pill = format!(" {chord} ");
            let suffix = " to exit ";
            // Compact reminder that the leader opens the command menu, so
            // the user can discover the palette / sidebar toggle without
            // having entered the menu yet. Empty when the leader is
            // disabled (the user cleared the setting).
            let leader_hint = if flash_ctrl_c {
                String::new()
            } else {
                state
                    .leader
                    .map(|l| format!(" \u{00b7} {} menu", live_send::display_chord(l)))
                    .unwrap_or_default()
            };
            // `preview_visible_rows` is the output-body height the renderer
            // last painted into (pane height minus the inner banner row only
            // when that banner is shown). Reuse it so the live `[offset/max]`
            // indicator agrees with the actual scroll math; deriving it from
            // `dimensions` with a fixed `- 1` would over-count the max by a
            // row whenever the info header is hidden.
            let visible_height = self.preview_visible_rows;
            // Pull `captured_lines` from whichever cache is on screen, not the
            // Agent cache unconditionally: in Terminal/Tool live mode the
            // wrong cache would show a stale or empty `[offset/max]`. Hidden
            // while the Ctrl+C flash is up so the reminder has room.
            let scroll = if flash_ctrl_c {
                String::new()
            } else {
                format_scroll_indicator(
                    self.active_captured_lines(),
                    visible_height,
                    self.preview_scroll_offset,
                )
                .unwrap_or_default()
            };
            // The Ctrl+C reminder, rendered just before the exit chord so it
            // reads as "Ctrl+C sent to agent · <chord> to exit". Empty unless
            // the flash window is open.
            let flash = if flash_ctrl_c {
                "Ctrl+C sent to agent \u{00b7} "
            } else {
                ""
            };
            // Spaces between chip→title and title→chord. Title gets the
            // budget after the fixed pieces; reserved last so the exit
            // chord never falls off on narrow terminals.
            let fixed_width = unicode_width::UnicodeWidthStr::width(chip.as_str())
                + 1 // single space after the chip
                + 2 // double space before the chord
                + unicode_width::UnicodeWidthStr::width(flash)
                + unicode_width::UnicodeWidthStr::width(chord_pill.as_str())
                + unicode_width::UnicodeWidthStr::width(suffix)
                + unicode_width::UnicodeWidthStr::width(leader_hint.as_str())
                + unicode_width::UnicodeWidthStr::width(scroll.as_str());
            let title_budget = (area.width as usize).saturating_sub(fixed_width);
            let title = truncate_to_width(&raw_title, title_budget);
            let mut spans: Vec<Span<'static>> = vec![
                chip_spans[0].clone(),
                chip_spans[1].clone(),
                Span::styled(" ", Style::default().bg(theme.background)),
                Span::styled(
                    title,
                    Style::default().fg(theme.text).bg(theme.background).bold(),
                ),
            ];
            if !scroll.is_empty() {
                spans.push(Span::styled(
                    scroll,
                    Style::default().fg(theme.help_key).bg(pill_bg).italic(),
                ));
            }
            spans.push(Span::styled("  ", Style::default().bg(theme.background)));
            if !flash.is_empty() {
                spans.push(Span::styled(
                    flash,
                    Style::default()
                        .fg(theme.running)
                        .bg(theme.background)
                        .bold(),
                ));
            }
            spans.push(Span::styled(
                chord_pill,
                Style::default()
                    .fg(theme.help_key)
                    .bg(theme.keycap_bg())
                    .bold(),
            ));
            spans.push(Span::styled(
                suffix,
                Style::default().fg(theme.dimmed).bg(theme.background),
            ));
            if !leader_hint.is_empty() {
                spans.push(Span::styled(
                    leader_hint,
                    Style::default()
                        .fg(theme.dimmed)
                        .bg(theme.background)
                        .italic(),
                ));
            }
            frame.render_widget(
                Paragraph::new(Line::from(spans)).style(Style::default().bg(theme.background)),
                area,
            );
            return;
        }

        // Match the regular footer surface to live-send's calm pane background,
        // with crisp tactile keycap chips (`theme.keycap_bg()`, distinct from
        // `theme.selection`) for every shortcut trigger.
        let key_style = Style::default()
            .fg(theme.accent)
            .bg(theme.keycap_bg())
            .bold();
        let desc_style = Style::default().fg(theme.dimmed).bg(theme.background);
        let sep_style = Style::default()
            .fg(theme.chrome_border())
            .bg(theme.background);
        let strict = self.strict_hotkeys;

        // A committed search (Enter pressed, search box closed, matches kept)
        // silently borrows bare `n` for match cycling — the search bar and its
        // `[i/N]` counter are gone, so the mode is otherwise invisible and `n`
        // changing meaning surprises users (#3038). Surface it in the footer.
        let committed_search = !self.search_active && !self.search_matches.is_empty();

        // Priority-tagged shortcut groups. Lower priority = kept longer when
        // the footer can't fit everything (iPhone Mosh landscape is ~80 cols,
        // where the full label set used to truncate Help/Quit). Essentials
        // (Nav / Enter / Help / Quit / Serve indicator) survive first;
        // Diff / Search / Mode / Group drop first. Groups render in the
        // declared order; a · separator is inserted between kept groups
        // at render time.
        let padded_keycaps = area.width >= 132;
        let mk = |key: &'static str, desc: &'static str| -> Vec<Span<'static>> {
            let cap = if padded_keycaps {
                if key.ends_with(' ') {
                    format!(" {key}")
                } else {
                    format!(" {key} ")
                }
            } else {
                key.to_string()
            };
            vec![
                Span::styled(cap, key_style),
                Span::styled(" ", desc_style),
                Span::styled(desc, desc_style),
            ]
        };
        // Key-only entry for keys universal enough that a description would be
        // noise (? for help, / for search). Saves footer width at iPhone-Mosh
        // sizes.
        let mk_key = |key: &'static str| -> Vec<Span<'static>> {
            let cap = if padded_keycaps {
                format!(" {key} ")
            } else {
                key.to_string()
            };
            vec![Span::styled(cap, key_style)]
        };

        // Key a footer button synthesizes on click. The registry matches on
        // the bare keycode (Shift implied by an uppercase char, Ctrl by the
        // flag), so a plain char and a Ctrl char cover every footer chord.
        let kc = |c: char| Some(KeyEvent::new(KeyCode::Char(c), KeyModifiers::NONE));
        let kctrl = |c: char| Some(KeyEvent::new(KeyCode::Char(c), KeyModifiers::CONTROL));
        let kenter = Some(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE));
        let ktab = Some(KeyEvent::new(KeyCode::Tab, KeyModifiers::NONE));

        // (priority, click-key, spans). `click-key` is `None` for the
        // non-actionable status indicators (Serve / watching), which render
        // but aren't clickable.
        let mut groups: Vec<(u8, Option<KeyEvent>, Vec<Span<'static>>)> = Vec::new();

        // Selected-session identity. Keep this out of live-send (which has its
        // own purpose-built footer above) and cap it to one third of the row so
        // it enriches the toolbar without crowding out the core action hints.
        // Density falls back full -> agent+state -> agent on narrower screens.
        if area.width >= 48 {
            if let Some(inst) = self
                .selected_session
                .as_deref()
                .and_then(|id| self.get_instance(id))
            {
                let context = footer_session_context(inst);
                let max_width = (area.width as usize / 3).clamp(10, 40);
                if let Some(density) = footer_context_density(&context, max_width) {
                    let state_style = match context.state {
                        "Running" => Style::default().fg(theme.running).bg(theme.background),
                        "Waiting" => Style::default().fg(theme.waiting).bg(theme.background),
                        "Error" => Style::default().fg(theme.error).bg(theme.background),
                        "Dormant" => Style::default().fg(theme.dormant()).bg(theme.background),
                        "Creating" => Style::default().fg(theme.accent).bg(theme.background),
                        _ => desc_style,
                    };
                    let mut spans = vec![
                        Span::styled(
                            "◆ ",
                            Style::default().fg(theme.title).bg(theme.background).bold(),
                        ),
                        Span::styled(context.agent, desc_style.add_modifier(Modifier::BOLD)),
                    ];
                    if matches!(
                        density,
                        FooterContextDensity::AgentState | FooterContextDensity::Full
                    ) {
                        spans.push(Span::styled(" · ", sep_style));
                        spans.push(Span::styled(context.state, state_style));
                    }
                    if density == FooterContextDensity::Full {
                        if let Some(detail) = context.detail {
                            spans.push(Span::styled(" · ", sep_style));
                            spans.push(Span::styled(detail, desc_style));
                        }
                    }
                    // Informational context yields before executable actions on
                    // constrained widths, preserving every established chord.
                    groups.push((5, None, spans));
                }
            }
        }

        // Serve indicator: shown only when the `aoe serve` daemon is live.
        // The TUI does not own the daemon, so we probe the PID file each
        // render. Mode comes from a PID-keyed cache so we don't read the
        // serve.mode file from disk on every frame.
        #[cfg(feature = "serve")]
        {
            let mode_label = crate::cli::serve::cached_serve_mode_label();
            if crate::cli::serve::daemon_pid().is_some() {
                let label = match mode_label {
                    Some(m) => format!(" \u{25CF} Serving ({}) ", m),
                    None => " \u{25CF} Serving ".to_string(),
                };
                groups.push((
                    0,
                    None,
                    vec![Span::styled(
                        label,
                        Style::default().fg(theme.running).bold(),
                    )],
                ));
            }
        }

        // Other-TUI indicator: shown only when more than one `aoe` TUI is
        // alive. Two TUIs watching the same agent sessions clash over pane
        // sizes (tmux reflows to the smallest attached client), so surface the
        // count as a heads-up. The value is recomputed on a throttle in the
        // app loop, not per frame.
        if self.active_tui_count > 1 {
            groups.push((
                0,
                None,
                vec![Span::styled(
                    format!(" \u{25C9} {} watching ", self.active_tui_count),
                    Style::default().fg(theme.accent).bold(),
                )],
            ));
        }

        // Pending-paste indicator: text was captured at the home view but
        // couldn't be routed yet (no runnable session selected). Surface a
        // high-priority hint so the user knows the paste/dictation didn't
        // vanish — pressing `m` after selecting a runnable session drains
        // pending_paste into the compose dialog.
        if let Some(buf) = &self.pending_paste {
            if !buf.is_empty() {
                let key = if strict { "M" } else { "m" };
                let desc = format!("send {} buffered", buf.chars().count());
                let spans = vec![
                    Span::styled(key, key_style),
                    Span::styled(" ", key_style),
                    Span::styled(
                        desc,
                        Style::default()
                            .fg(theme.running)
                            .bg(theme.background)
                            .bold(),
                    ),
                ];
                groups.push((0, kc(if strict { 'M' } else { 'm' }), spans));
            }
        }

        // On a session row Enter and Tab are complements: `default_attach_mode`
        // routes Enter to live-send or tmux attach, and Tab does the other one.
        // Both labels resolve here so they can never advertise the same action
        // twice. Acp rows ignore the setting entirely (Enter opens the
        // structured view; Tab mirrors it or no-ops), so they keep the plain
        // "Attach" label and advertise no complement. Mirrors the wording
        // `HelpOverlay` uses for the same pairing (`src/tui/components/help.rs`).
        let (enter_action_text, tab_action_text) = match self.flat_items.get(self.cursor) {
            Some(Item::Group {
                collapsed: true, ..
            }) => (Some("Expand"), None),
            Some(Item::Group {
                collapsed: false, ..
            }) => (Some("Collapse"), None),
            Some(Item::Session { id, .. }) => {
                if self
                    .get_instance(id)
                    .is_some_and(|inst| inst.is_structured())
                {
                    (Some("Attach"), None)
                } else if matches!(
                    self.default_attach_mode(id),
                    Some(crate::session::AttachMode::LiveSend)
                ) {
                    (Some("Live"), Some("Attach"))
                } else {
                    (Some("Attach"), Some("Live"))
                }
            }
            None => (None, None),
        };
        if let Some(enter_action_text) = enter_action_text {
            // U+21B5 (↵) renders Enter/Return in one cell across most fonts;
            // saves 4 cols vs the literal word and matches k9s/lazygit/fzf
            // conventions. Trailing space inside the key string adds a second
            // visual gap before the description — at most fonts the arrow
            // glyph fills its cell tightly and a single mk-internal space
            // looks too close to the desc.
            groups.push((0, kenter, mk("↵ ", enter_action_text)));
        }
        if let Some(tab_action_text) = tab_action_text {
            groups.push((1, ktab, mk("⇥ ", tab_action_text)));
        }

        groups.push((
            2,
            kc(if strict { 'T' } else { 't' }),
            mk(if strict { "T" } else { "t" }, "View"),
        ));
        if matches!(self.view_mode, ViewMode::Tool(_)) {
            groups.push((1, kc(';'), mk(";", "Back")));
        } else if !self.tool_configs.is_empty() {
            groups.push((2, kc(';'), mk(";", "Tools")));
        }
        groups.push((
            3,
            if strict { kctrl('g') } else { kc('g') },
            mk(if strict { "^G" } else { "g" }, "Group"),
        ));

        // c: container/host toggle hint for sandboxed sessions in Terminal view
        if self.view_mode == ViewMode::Terminal {
            if let Some(id) = &self.selected_session {
                if let Some(inst) = self.get_instance(id) {
                    if inst.is_sandboxed() {
                        groups.push((
                            4,
                            kc(if strict { 'C' } else { 'c' }),
                            mk(if strict { "C" } else { "c" }, "Mode"),
                        ));
                    }
                }
            }
        }

        // New session. In non-strict mode bare `n` is the usual chord, but while
        // a committed search borrows `n` for cycling, advertise Shift+N (which
        // still creates, #3038) so the footer never claims `n` makes a session
        // when it actually cycles. Strict already uses `N`, so it needs no swap.
        let new_uses_shift = committed_search && !strict;
        groups.push((
            2,
            kc(if strict || new_uses_shift { 'N' } else { 'n' }),
            mk(if strict || new_uses_shift { "N" } else { "n" }, "New"),
        ));

        // Priority 1: user's core daily workflow (message / del).
        // These survive the greedy pack under narrow-pane widths (iPad
        // Termius / Moshi ~80 cols) because they're the actions the user
        // reaches for most often. Del stays at p3, less frequent,
        // OK to drop first.
        if self.selected_session.is_some() {
            groups.push((
                1,
                kc(if strict { 'M' } else { 'm' }),
                mk(if strict { "M" } else { "m" }, "Msg"),
            ));
        }
        if !self.flat_items.is_empty() {
            groups.push((
                3,
                kc(if strict { 'D' } else { 'd' }),
                mk(if strict { "D" } else { "d" }, "Del"),
            ));
        }
        // Archive / Snooze only render in Attention sort: they shape the
        // Attention queue and do nothing visible in Newest / Created / Last
        // Accessed, so they would just take footer space there.
        let in_attention = self.sort_order == SortOrder::Attention;
        if in_attention {
            if !self.flat_items.is_empty() {
                groups.push((
                    1,
                    kc(if strict { 'Z' } else { 'z' }),
                    mk(if strict { "Z" } else { "z" }, "Archive"),
                ));
            }
            if self.selected_session.is_some() {
                groups.push((
                    1,
                    kc(if strict { 'H' } else { 'h' }),
                    mk(if strict { "H" } else { "h" }, "Snooze"),
                ));
            }
        }
        // Fav follows the key's own gate (`Context::FavoritesUsable`): usable in
        // Attention, or in any sort order while `favorites_first` is on, so the
        // footer advertises it wherever `f` actually does something.
        if self.selected_session.is_some() && (in_attention || crate::session::favorites_first()) {
            groups.push((
                1,
                kc(if strict { 'F' } else { 'f' }),
                mk(if strict { "F" } else { "f" }, "Fav"),
            ));
        }

        // Committed-search cue: spell out that `n` cycles matches and `Esc`
        // clears (#3038). The `[i/N]` counter lives on the persistent search bar
        // at the bottom of the list, so it isn't duplicated here. Priority 0 so
        // it survives the greedy pack; clicking it cycles to the next match.
        if committed_search {
            let hint = vec![
                Span::styled("n", key_style),
                Span::styled(" next ", desc_style),
                Span::styled("Esc", key_style),
                Span::styled(" clear", desc_style),
            ];
            groups.push((0, kc('n'), hint));
        }

        groups.push((4, kc('/'), mk_key("/")));
        groups.push((
            4,
            if strict { kctrl('d') } else { kc('D') },
            mk(if strict { "^D" } else { "D" }, "Diff"),
        ));
        groups.push((1, kctrl('k'), mk("^K", "Cmds")));
        groups.push((0, kc('?'), mk_key("?")));

        // Greedy pack by priority. Width of a group = sum of span char counts;
        // separator between kept groups adds 3 cols each (" · "). Reserve 1
        // col for the leading space margin.
        // Display-cell width (not `chars().count()`) so the greedy pack and
        // the click rects line up with the cells ratatui actually paints.
        let widths: Vec<usize> = groups
            .iter()
            .map(|(_, _, g)| g.iter().map(|s| s.width()).sum::<usize>())
            .collect();

        // Tips badge: pinned to the bottom-right of the footer and clickable. It
        // takes priority over the keybind hints, the greedy pack below reserves
        // its width first, so on a thin terminal the hints drop rather than
        // collide with it. Hidden when nothing is unseen / tips disabled
        // (`tips_unseen` is zero then) or when even the badge can't fit.
        // Hover highlight mirrors a session row and stands out from the calm
        // footer background.
        let badge_bg = if self.tips_badge_hovered {
            theme.session_selection
        } else {
            theme.pill_bg()
        };
        let badge_line = (self.tips_unseen > 0).then(|| {
            Line::from(Span::styled(
                format!(" \u{1f4a1} {} tips ", self.tips_unseen),
                Style::default().fg(theme.accent).bold().bg(badge_bg),
            ))
        });
        let badge_width = badge_line.as_ref().map(|l| l.width()).unwrap_or(0);
        let badge_fits = badge_width > 0 && badge_width <= area.width as usize;
        let badge_reserve = if badge_fits { badge_width + 1 } else { 0 };

        let avail = (area.width as usize)
            .saturating_sub(1)
            .saturating_sub(badge_reserve);

        let mut order: Vec<usize> = (0..groups.len()).collect();
        order.sort_by_key(|&i| groups[i].0);

        let mut keep = vec![false; groups.len()];
        let mut used = 0usize;
        let mut count = 0usize;
        for i in order {
            let sep = if count == 0 { 0 } else { 2 };
            if used + widths[i] + sep <= avail {
                keep[i] = true;
                used += widths[i] + sep;
                count += 1;
            }
        }

        // Inverted-chip highlight for the button under the pointer, matching
        // the live-send chip's fg/bg swap so hover reads as "this is clickable".
        let hover_style = Style::default()
            .fg(theme.background)
            .bg(theme.accent)
            .bold();

        let mut spans: Vec<Span> = vec![Span::styled(" ", Style::default().bg(theme.background))];
        let mut first = true;
        // Column of the next span; starts past the leading space margin. Used
        // to record each clickable button's hit rect as it's laid out.
        let mut col = area.x.saturating_add(1);
        for (i, (_, key, group)) in groups.into_iter().enumerate() {
            if !keep[i] {
                continue;
            }
            if !first {
                spans.push(Span::styled("  ", Style::default().bg(theme.background)));
                col = col.saturating_add(2);
            }
            let width = widths[i] as u16;
            match key {
                Some(key) => {
                    self.footer_buttons.push((
                        Rect {
                            x: col,
                            y: area.y,
                            width,
                            height: area.height,
                        },
                        key,
                    ));
                    if self.footer_hover == Some(key) {
                        for s in group {
                            spans.push(Span::styled(s.content, hover_style));
                        }
                    } else {
                        spans.extend(group);
                    }
                }
                None => spans.extend(group),
            }
            col = col.saturating_add(width);
            first = false;
        }

        let status = Paragraph::new(Line::from(spans)).style(Style::default().bg(theme.background));
        frame.render_widget(status, area);

        // Draw the badge over the reserved right edge and remember its rect so
        // a click there opens the tips overlay.
        if badge_fits {
            if let Some(line) = badge_line {
                let bw = badge_width as u16;
                let rect = Rect {
                    x: area.x + area.width.saturating_sub(bw),
                    y: area.y,
                    width: bw,
                    height: 1,
                };
                frame.render_widget(
                    Paragraph::new(line).style(Style::default().bg(badge_bg)),
                    rect,
                );
                self.tips_badge_rect = Some(rect);
            }
        }
    }

    fn render_update_bar(
        &self,
        frame: &mut Frame,
        area: Rect,
        theme: &Theme,
        info: Option<&UpdateInfo>,
        status: Option<&str>,
        image_update: Option<&ImageUpdate>,
    ) {
        let key_style = Style::default().fg(theme.help_key).bold();
        let text_style = Style::default().fg(theme.text);
        let muted_style = Style::default().fg(theme.secondary_text());
        // The Update key is `u` (`Ctrl+u` in strict mode); pull the label from
        // the binding registry so this hint can't drift from the dispatcher.
        let update_key =
            super::bindings::label(super::bindings::ActionId::Update, self.strict_hotkeys);
        // Precedence (highest first): transient status, app update, then the
        // sandbox-image update. Only one banner shows at a time, so its keys
        // ([u]/[Ctrl+x]) are unambiguous; a lower-priority banner surfaces once
        // the ones above it clear.
        let spans: Vec<Span<'static>> = if let Some(s) = status {
            vec![
                Span::styled(format!(" {s}  "), text_style.bold()),
                Span::styled("[Ctrl+x]", key_style),
                Span::styled(" dismiss", muted_style),
            ]
        } else if let Some(info) = info {
            // Reassure users (issue #2220) that updating is safe: it never
            // tears down or interrupts running sessions. Kept after the keys so
            // the action hints stay visible first on narrow terminals.
            vec![
                Span::styled(" ✦ ", key_style),
                Span::styled("update available ", muted_style),
                Span::styled(
                    format!("{} → {}  ", info.current_version, info.latest_version),
                    text_style.bold(),
                ),
                Span::styled(format!("[{update_key}]"), key_style),
                Span::styled(" update  ", muted_style),
                Span::styled("[Ctrl+x]", key_style),
                Span::styled(" dismiss  ", muted_style),
                Span::styled("·", Style::default().fg(theme.chrome_border())),
                Span::styled("  running sessions stay safe", muted_style),
            ]
        } else if image_update.is_some() {
            vec![
                Span::styled(" ✦ ", key_style),
                Span::styled("sandbox image update available  ", text_style),
                Span::styled(format!("[{update_key}]"), key_style),
                Span::styled(" pull  ", muted_style),
                Span::styled("[Ctrl+x]", key_style),
                Span::styled(" dismiss", muted_style),
            ]
        } else {
            return;
        };
        let bar = Paragraph::new(Line::from(spans)).style(Style::default().bg(theme.selection));
        frame.render_widget(bar, area);
    }

    /// Render a transient status toast as a floating 1-row pill anchored along
    /// the bottom edge without altering `content_area` / `preview_pane_area`
    /// height (fixes J2 41->40->41 preview jitter on transient toasts).
    fn render_transient_toast_overlay(
        &self,
        frame: &mut Frame,
        area: Rect,
        theme: &Theme,
        status: &str,
    ) {
        if area.width < 4 || area.height == 0 {
            return;
        }
        let key_style = Style::default()
            .fg(theme.help_key)
            .bg(theme.selection)
            .bold();
        let text_style = Style::default().fg(theme.text).bg(theme.selection).bold();
        let muted_style = Style::default()
            .fg(theme.secondary_text())
            .bg(theme.selection);
        let spans = vec![
            Span::styled(format!(" {status}  "), text_style),
            Span::styled("[Ctrl+x]", key_style),
            Span::styled(" dismiss ", muted_style),
        ];
        let line = Line::from(spans);
        let pill_w = (line.width() as u16).min(area.width);
        let x = area.x.saturating_add(area.width.saturating_sub(pill_w) / 2);
        let pill_rect = Rect {
            x,
            y: area.bottom().saturating_sub(1),
            width: pill_w,
            height: 1,
        };
        frame.render_widget(ratatui::widgets::Clear, pill_rect);
        frame.render_widget(
            Paragraph::new(line).style(Style::default().bg(theme.selection)),
            pill_rect,
        );
    }
}

/// Offset a centered placeholder block softly down into the upper-middle third
/// of `area` so empty/archived/stopped cards float calmly instead of crowding
/// the top edge.
fn centered_placeholder_area(area: Rect, line_count: usize) -> Rect {
    if area.height == 0 {
        return area;
    }
    let top_pad = area.height.saturating_sub(line_count as u16) / 3;
    Rect {
        x: area.x,
        y: area.y.saturating_add(top_pad),
        width: area.width,
        height: area.height.saturating_sub(top_pad),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    // The preview split geometry (header / banner / output rows) is now owned
    // by `preview::PreviewLayout`; its tests live alongside it in
    // `components/preview.rs`. The render-side regression is covered end to end
    // by `preview_visible_rows_equal_output_area_with_info_shown` in
    // `home/tests.rs`, which renders a real frame and asserts
    // `preview_visible_rows == preview_pane_area.height`.

    fn pane_cursor(x: u16, y: u16, visible: bool, pane_height: u16) -> crate::tmux::PaneCursor {
        crate::tmux::PaneCursor {
            x,
            y,
            visible,
            pane_height,
            history_size: 0,
            pane_width: 0,
            alternate_on: false,
            mouse_tracking: false,
            mouse_sgr: false,
            mouse_all: false,
            position_reliable: true,
            composite_pane0: None,
        }
    }

    fn geo(id: &str, cols: u16, rows: u16) -> (String, u16, u16) {
        (id.to_string(), cols, rows)
    }

    #[test]
    fn footer_context_surfaces_agent_state_and_short_branch() {
        let mut inst = crate::session::Instance::new("theme-pass", "/tmp/repo");
        inst.tool = "codex".to_string();
        inst.status = Status::Waiting;
        inst.worktree_info = Some(crate::session::WorktreeInfo {
            branch: "feature/kanagawa-footer".to_string(),
            main_repo_path: "/tmp/repo".to_string(),
            managed_by_aoe: true,
            created_at: Utc::now(),
            base_branch: Some("main".to_string()),
        });

        let context = footer_session_context(&inst);
        assert_eq!(context.agent, "Codex");
        assert_eq!(context.state, "Waiting");
        assert_eq!(context.detail.as_deref(), Some("kanagawa-fo…"));
        assert_eq!(
            footer_context_density(&context, 40),
            Some(FooterContextDensity::Full)
        );
        assert_eq!(
            footer_context_density(&context, 17),
            Some(FooterContextDensity::AgentState)
        );
        assert_eq!(
            footer_context_density(&context, 7),
            Some(FooterContextDensity::Agent)
        );
        assert_eq!(footer_context_density(&context, 6), None);
    }

    #[test]
    fn footer_context_prefers_structured_agent_identity() {
        let mut inst = crate::session::Instance::new("structured", "/tmp/repo");
        inst.tool = "aoe-agent".to_string();
        inst.agent_name = Some("claude-code".to_string());
        inst.source_profile = "work".to_string();

        let context = footer_session_context(&inst);
        assert_eq!(context.agent, "Claude");
        assert_eq!(context.state, "Idle");
        assert_eq!(context.detail.as_deref(), Some("@work"));
    }

    #[test]
    fn live_send_badge_names_the_destination() {
        let mut inst = crate::session::Instance::new("live-badge", "/tmp/repo");
        inst.tool = "codex".to_string();

        assert_eq!(
            live_send_destination_label(&live_send::LiveSendTarget::Agent, Some(&inst)),
            "CODEX"
        );
        inst.agent_name = Some("claude-code".to_string());
        assert_eq!(
            live_send_destination_label(&live_send::LiveSendTarget::Agent, Some(&inst)),
            "CLAUDE"
        );
        assert_eq!(
            live_send_destination_label(&live_send::LiveSendTarget::Terminal, Some(&inst)),
            "TERMINAL"
        );
        assert_eq!(
            live_send_destination_label(&live_send::LiveSendTarget::ContainerTerminal, Some(&inst),),
            "CONTAINER"
        );
        assert_eq!(
            live_send_destination_label(
                &live_send::LiveSendTarget::Tool("database-shell".to_string()),
                Some(&inst),
            ),
            "DATABASE SHELL"
        );
        assert_eq!(
            live_send_destination_label(&live_send::LiveSendTarget::Agent, None),
            "AGENT"
        );
    }

    #[test]
    fn passive_resize_arms_before_firing() {
        // A geometry change resizes only on its second consecutive sighting.
        let synced = geo("a", 141, 43);
        let want = geo("a", 141, 40);
        assert_eq!(
            passive_resize_step(&want, Some(&synced), None),
            PassiveResizeStep::Arm,
        );
        assert_eq!(
            passive_resize_step(&want, Some(&synced), Some(&want)),
            PassiveResizeStep::Fire,
        );
    }

    #[test]
    fn passive_resize_ignores_one_frame_toast_geometry() {
        // The EnterLiveSend / SendMessage toast frame: output rect drops one
        // row for a single refresh, then returns. Neither the shrink nor the
        // bounce-back may reach tmux; the double SIGWINCH is the cursor
        // jiggle users saw on live-send entry.
        let steady = geo("a", 141, 43);
        let toast = geo("a", 141, 42);
        // Toast frame: shrink is armed, not fired.
        assert_eq!(
            passive_resize_step(&toast, Some(&steady), None),
            PassiveResizeStep::Arm,
        );
        // Post-toast frame: back in sync, and the caller drops the armed
        // geometry so a later real change still needs two sightings.
        assert_eq!(
            passive_resize_step(&steady, Some(&steady), Some(&toast)),
            PassiveResizeStep::InSync,
        );
    }

    #[test]
    fn passive_resize_refires_while_unsynced() {
        // A Fire whose tmux-side resize couldn't happen (session not started
        // yet, or an active size owner) leaves synced empty and pending
        // armed, so the next refresh fires again instead of re-arming.
        let want = geo("a", 141, 43);
        assert_eq!(
            passive_resize_step(&want, None, Some(&want)),
            PassiveResizeStep::Fire,
        );
    }

    #[test]
    fn passive_resize_session_switch_rearms() {
        // Selecting a different session is a new geometry key: it must go
        // through Arm again rather than firing against the stale pending.
        let pending = geo("a", 141, 43);
        let want = geo("b", 141, 43);
        assert_eq!(
            passive_resize_step(&want, None, Some(&pending)),
            PassiveResizeStep::Arm,
        );
    }

    #[test]
    fn live_cursor_maps_directly_when_pane_matches_output() {
        // Pane sized to the output area (the steady-state live-send case): the
        // delta is zero, so cursor (x, y) maps onto output.{x,y} + (x, y). A
        // full-height capture (line_count >= visible_rows) bottom-anchors.
        let output = Rect::new(40, 5, 80, 24);
        let pos = map_live_preview_cursor(output, 24, 200, pane_cursor(3, 2, true, 24));
        assert_eq!(pos, Some(Position::new(43, 7)));
    }

    #[test]
    fn live_cursor_anchored_to_bottom_when_pane_taller_than_output() {
        // Pane is 24 rows but only 10 are visible (top clipped). The capture
        // overflows the output, so the bottom 10 pin to the output: a cursor on
        // the last screen row (y=23) lands on the output's last row; a cursor in
        // the clipped top maps out and drops.
        let output = Rect::new(0, 0, 80, 10);
        assert_eq!(
            map_live_preview_cursor(output, 10, 100, pane_cursor(0, 23, true, 24)),
            Some(Position::new(0, 9)),
        );
        assert_eq!(
            map_live_preview_cursor(output, 10, 100, pane_cursor(0, 5, true, 24)),
            None,
        );
    }

    #[test]
    fn live_cursor_tracks_top_anchored_short_capture() {
        // #2742: the pane is a row shorter than the output (status-bar chrome, or
        // the frame after a resize) and its capture does not overflow, so the
        // renderer paints from the top (`compute_scroll` returns 0). The cursor
        // must anchor to the same top, not to `visible_rows` as if the capture
        // filled the output; otherwise it paints one row below the typed text.
        let output = Rect::new(0, 0, 80, 24);
        // 23-row alt-screen pane, capture is exactly its 23 lines (no scrollback
        // to overflow the 24-row output). Cursor on the pane's last row (y=22).
        let short = pane_cursor(5, 22, true, 23);
        assert_eq!(
            map_live_preview_cursor(output, 24, 23, short),
            Some(Position::new(5, 22)),
            "top-anchored capture must not drift the cursor down a row",
        );
        // The buggy formula (`visible_rows - pane_height`) would place it at
        // row 23; assert the fix does not.
        assert_ne!(
            map_live_preview_cursor(output, 24, 23, short),
            Some(Position::new(5, 23)),
        );
        // Cursor on the pane's top row lands on the output's top row.
        assert_eq!(
            map_live_preview_cursor(output, 24, 23, pane_cursor(0, 0, true, 23)),
            Some(Position::new(0, 0)),
        );
    }

    #[test]
    fn live_cursor_hidden_or_out_of_bounds_paints_nothing() {
        let output = Rect::new(0, 0, 80, 24);
        // DECTCEM-hidden cursor: nothing to paint.
        assert_eq!(
            map_live_preview_cursor(output, 24, 200, pane_cursor(3, 2, false, 24)),
            None,
        );
        // Column past the output width is dropped rather than clamped.
        assert_eq!(
            map_live_preview_cursor(output, 24, 200, pane_cursor(80, 2, true, 24)),
            None,
        );
    }

    #[test]
    fn preview_selection_hides_cursor_and_unstable_cell_modifiers() {
        let cursor_cases = [
            (true, 0, false, true),
            (true, 0, true, false),
            (true, 1, false, false),
            (false, 0, false, false),
        ];
        for (live, offset, selected, expected) in cursor_cases {
            assert_eq!(
                live_preview_cursor_enabled(live, offset, selected),
                expected,
                "live={live}, offset={offset}, selected={selected}"
            );
        }

        let mut cell = ratatui::buffer::Cell::default();
        cell.modifier = Modifier::BOLD
            | Modifier::REVERSED
            | Modifier::SLOW_BLINK
            | Modifier::RAPID_BLINK
            | Modifier::HIDDEN;
        apply_preview_selection_style(&mut cell, Color::White, Color::Blue);
        assert_eq!(cell.fg, Color::White);
        assert_eq!(cell.bg, Color::Blue);
        assert_eq!(cell.modifier, Modifier::BOLD);
    }

    #[test]
    fn selected_row_style_preserves_readable_status_color() {
        let theme = crate::tui::styles::load_theme_with_mode("empire", false);
        let style = Style::default().fg(theme.running);

        assert_eq!(selected_row_style(style, &theme).fg, Some(theme.running));
    }

    #[test]
    fn idle_poll_due_trusts_a_vt_worker_and_bounds_a_capture_worker() {
        let past_cadence = PREVIEW_REFRESH_MS + 1;
        let past_ceiling = WORKER_TRUST_CEILING_MS + 1;
        let cases = [
            (false, PREVIEW_REFRESH_MS, false, false, false),
            (false, PREVIEW_REFRESH_MS, true, true, false),
            (false, past_cadence, false, false, true),
            (false, past_cadence, false, true, true),
            (false, past_cadence, true, true, false),
            (false, past_ceiling, true, true, false),
            (false, past_cadence, true, false, false),
            (false, past_ceiling, true, false, true),
            (true, past_cadence, false, false, false),
            (true, past_ceiling, true, false, false),
        ];
        for (frozen, elapsed, covered, vt, expected) in cases {
            assert_eq!(
                idle_poll_due(frozen, elapsed, covered, vt),
                expected,
                "frozen={frozen} elapsed={elapsed} covered={covered} vt={vt}"
            );
        }
    }

    #[test]
    fn worker_pulse_step_trusts_running_worker_and_flags_wedged_one() {
        let t0 = Instant::now();
        let within = t0 + WORKER_PULSE_TIMEOUT - Duration::from_millis(1);
        let past = t0 + WORKER_PULSE_TIMEOUT;

        assert_eq!(worker_pulse_step(7, None, t0), (false, Some((7, t0))));
        assert_eq!(
            worker_pulse_step(8, Some((7, t0)), within),
            (true, Some((8, within)))
        );
        assert_eq!(
            worker_pulse_step(7, Some((7, t0)), within),
            (true, Some((7, t0)))
        );
        assert_eq!(
            worker_pulse_step(7, Some((7, t0)), past),
            (false, Some((7, t0)))
        );
    }

    #[test]
    fn selected_row_style_sets_text_for_default_foreground() {
        let theme = crate::tui::styles::load_theme_with_mode("empire", false);
        let style = Style::default();

        assert_eq!(selected_row_style(style, &theme).fg, Some(theme.text));
    }

    #[test]
    fn selected_row_style_falls_back_when_color_clashes() {
        let mut theme = crate::tui::styles::load_theme_with_mode("empire", false);
        theme.dimmed = theme.session_selection;
        let style = Style::default().fg(theme.dimmed);

        assert_eq!(selected_row_style(style, &theme).fg, Some(theme.text));
    }

    #[test]
    fn compose_list_title_omits_profile_and_suffix_at_defaults() {
        // Default group/sort and no profile filter: title is just the prefix,
        // no `[all]` tag, no parenthesized suffix.
        let title = compose_list_title("aoe", None, GroupByMode::Manual, SortOrder::Newest);
        assert_eq!(title, " aoe ");
    }

    #[test]
    fn compose_list_title_includes_profile_when_filter_active() {
        let title = compose_list_title(
            "aoe",
            Some("my-profile"),
            GroupByMode::Manual,
            SortOrder::Newest,
        );
        assert_eq!(title, " aoe [my-profile] ");
    }

    #[test]
    fn compose_list_title_shows_by_project_only() {
        let title = compose_list_title("aoe", None, GroupByMode::Project, SortOrder::Newest);
        assert_eq!(title, " aoe · project ");
    }

    #[test]
    fn compose_list_title_group_by_suffix_per_mode() {
        let cases = [
            (GroupByMode::Manual, ""),
            (GroupByMode::Project, " · project"),
            (GroupByMode::Org, " · org"),
        ];
        for (mode, suffix) in cases {
            let title = compose_list_title("aoe", None, mode, SortOrder::Newest);
            assert_eq!(title, format!(" aoe{suffix} "), "{mode:?}");
        }
    }

    #[test]
    fn compose_list_title_shows_sort_only_when_non_default() {
        let title = compose_list_title("aoe", None, GroupByMode::Manual, SortOrder::LastActivity);
        assert_eq!(title, " aoe · Recent ");
    }

    #[test]
    fn compose_list_title_merges_group_and_sort_suffixes() {
        let title = compose_list_title(
            "aoe",
            Some("alpha"),
            GroupByMode::Project,
            SortOrder::LastActivity,
        );
        assert_eq!(title, " aoe [alpha] · project · Recent ");
    }

    #[test]
    fn compose_list_title_default_sort_drops_suffix_segment() {
        // Newest is the default; it must not appear in the title even when
        // group mode contributes its own suffix piece.
        let title = compose_list_title("aoe", None, GroupByMode::Project, SortOrder::Newest);
        assert_eq!(title, " aoe · project ");
    }

    #[test]
    fn compose_list_title_supports_tool_prefix() {
        let title = compose_list_title("Tool: foo", None, GroupByMode::Manual, SortOrder::AZ);
        assert_eq!(title, " Tool: foo · A-Z ");
    }

    #[test]
    fn compose_list_title_supports_terminal_prefix() {
        // Terminal view mode uses the "Terminals" prefix; verify it flows
        // through the helper just like the Agent and Tool prefixes do.
        let title = compose_list_title(
            "Terminals",
            Some("work"),
            GroupByMode::Project,
            SortOrder::Newest,
        );
        assert_eq!(title, " Terminals [work] · project ");
    }

    #[test]
    fn compose_list_title_default_sort_with_project_and_profile() {
        // Matrix cell: default sort + project group + active profile.
        let title = compose_list_title(
            "aoe",
            Some("alpha"),
            GroupByMode::Project,
            SortOrder::Newest,
        );
        assert_eq!(title, " aoe [alpha] · project ");
    }

    #[test]
    fn compose_list_title_non_default_sort_with_profile_only() {
        // Matrix cell: non-default sort + manual group + active profile.
        let title = compose_list_title(
            "aoe",
            Some("alpha"),
            GroupByMode::Manual,
            SortOrder::LastActivity,
        );
        assert_eq!(title, " aoe [alpha] · Recent ");
    }

    #[test]
    fn compose_list_title_non_default_sort_with_project_no_profile() {
        // Matrix cell: non-default sort + project group + no profile.
        let title = compose_list_title("aoe", None, GroupByMode::Project, SortOrder::LastActivity);
        assert_eq!(title, " aoe · project · Recent ");
    }

    #[test]
    fn compose_list_title_renders_oldest_sort_label() {
        let title = compose_list_title("aoe", None, GroupByMode::Manual, SortOrder::Oldest);
        assert_eq!(title, " aoe · Oldest ");
    }

    #[test]
    fn compose_list_title_renders_za_sort_label() {
        let title = compose_list_title("aoe", None, GroupByMode::Manual, SortOrder::ZA);
        assert_eq!(title, " aoe · Z-A ");
    }

    #[test]
    fn profile_short_code_multi_segment_takes_initials() {
        assert_eq!(profile_short_code("forit-backup"), "fb");
        assert_eq!(profile_short_code("pivot-main"), "pm");
        assert_eq!(profile_short_code("wma-work"), "ww");
    }

    #[test]
    fn profile_short_code_single_segment_takes_first_three() {
        assert_eq!(profile_short_code("default"), "def");
        assert_eq!(profile_short_code("ForIT"), "for");
    }

    #[test]
    fn profile_short_code_caps_at_four_chars() {
        assert_eq!(profile_short_code("a-b-c-d-e-f"), "abcd");
    }

    #[test]
    fn profile_short_code_lowercases_and_ignores_empty_segments() {
        assert_eq!(profile_short_code("Forit_Backup"), "fb");
        assert_eq!(profile_short_code("--foo--"), "foo");
        assert_eq!(profile_short_code(""), "");
    }

    #[test]
    fn format_relative_age_none_returns_empty() {
        assert_eq!(format_relative_age(None), "");
    }

    #[test]
    fn format_relative_age_future_timestamp_returns_less_than_1m() {
        let future = Utc::now() + chrono::Duration::hours(1);
        assert_eq!(format_relative_age(Some(future)), "<1m");
    }

    #[test]
    fn format_relative_age_recent_returns_less_than_1m() {
        let recent = Utc::now() - chrono::Duration::seconds(30);
        assert_eq!(format_relative_age(Some(recent)), "<1m");
    }

    #[test]
    fn format_relative_age_minutes() {
        let ts = Utc::now() - chrono::Duration::minutes(5);
        assert_eq!(format_relative_age(Some(ts)), "5m");
    }

    #[test]
    fn format_relative_age_hours() {
        let ts = Utc::now() - chrono::Duration::hours(3);
        assert_eq!(format_relative_age(Some(ts)), "3h");
    }

    #[test]
    fn format_relative_age_days() {
        let ts = Utc::now() - chrono::Duration::days(7);
        assert_eq!(format_relative_age(Some(ts)), "7d");
    }

    #[test]
    fn format_relative_age_months() {
        let ts = Utc::now() - chrono::Duration::days(60);
        assert_eq!(format_relative_age(Some(ts)), "2mo");
    }

    #[test]
    fn capture_lines_for_adds_buffer_to_height() {
        assert_eq!(capture_lines_for(30, 0), 50);
    }

    #[test]
    fn clamp_scroll_to_capture_uses_visible_height_verbatim() {
        // Content exactly fills a 40-row banner-less pane: visible_height == 40,
        // so there is nothing to scroll back to and any offset clamps to 0.
        // The pre-fix code derived `area_height - 1` internally, which left a
        // phantom max offset of 1 and stalled live-follow a row early.
        assert_eq!(clamp_scroll_to_capture(1, 40, 40), 0);
        assert_eq!(clamp_scroll_to_capture(5, 40, 40), 0);
    }

    #[test]
    fn clamp_scroll_to_capture_allows_real_scrollback() {
        // 60 captured lines into a 40-row view leaves 20 rows of real history;
        // offsets within that range pass through, larger ones clamp to the max.
        assert_eq!(clamp_scroll_to_capture(10, 60, 40), 10);
        assert_eq!(clamp_scroll_to_capture(50, 60, 40), 20);
    }

    #[test]
    fn capture_lines_for_captures_full_scrollback_while_reading() {
        // A non-zero offset within the baseline switches to the wide reading
        // window so the snapshot spans the whole scrollback and is captured
        // once, instead of a window that tracks (and re-anchors to) the live
        // edge each notch.
        let baseline = 30 + READING_CAPTURE_LINES as usize + CAPTURE_BUFFER as usize;
        assert_eq!(capture_lines_for(30, 1), baseline);
        assert_eq!(capture_lines_for(30, 200), baseline);
        // Past the baseline the window grows with the offset so a pane whose
        // tmux history-limit exceeds READING_CAPTURE_LINES stays readable to its
        // top instead of clamping at 2000 lines.
        let deep = READING_CAPTURE_LINES as usize + 3000;
        assert_eq!(
            capture_lines_for(30, deep as u16),
            30 + deep + CAPTURE_BUFFER as usize
        );
    }

    #[test]
    fn preview_frozen_while_reading_or_selecting() {
        // Live edge, no selection: follow live output.
        assert!(!preview_frozen(0, false));
        // Scrolled off the live edge: hold the snapshot so streaming output
        // can't yank the read position.
        assert!(preview_frozen(1, false));
        // Selection in flight at the live edge: hold so the drag anchors
        // (or a finalized highlight) don't slide off their text.
        assert!(preview_frozen(0, true));
        assert!(preview_frozen(5, true));
    }

    #[test]
    fn capture_lines_for_grows_without_overflow() {
        // usize arithmetic: an extreme offset extends the window past u16
        // without wrapping (u16::MAX height + u16::MAX depth + buffer).
        assert_eq!(
            capture_lines_for(u16::MAX, u16::MAX),
            u16::MAX as usize * 2 + CAPTURE_BUFFER as usize
        );
    }

    #[test]
    fn capture_window_stale_breaks_the_fork_loop_at_history_top() {
        // Frozen: exact coverage test, no CAPTURE_BUFFER headroom. At the top
        // the offset is clamped to captured - visible_rows, so the viewport is
        // exactly covered and no re-capture fires (the per-frame capture-pane
        // fork loop). Uses visible_rows, not the raw pane height.
        assert!(!capture_window_stale(true, 100, /*height*/ 999, 20, 80));
        // A viewport that genuinely runs past the captured content still
        // refreshes so a deeper read can grow the window.
        assert!(capture_window_stale(true, 100, 999, 20, 90));
        // Not frozen (the live edge, scroll 0): a cold cache still forces the
        // first capture, but a warm one is covered even when it is shorter than
        // height + CAPTURE_BUFFER, because an exhausted pane has no more lines to
        // give. This is the live-view counterpart of the frozen fix above.
        let height = 30u16; // capture_lines_for(30, 0) = 50
                            // Cold cache: nothing captured yet, so the first capture must fire.
        assert!(capture_window_stale(false, 0, height, 20, 0));
        // Alternate-screen agent: capture is exactly `height` (no scrollback),
        // always short of the 50-line request. Must read as covered, not stale.
        assert!(!capture_window_stale(false, height as usize, height, 20, 0));
        // Main-screen pane with scrollback: full height + BUFFER, covered.
        assert!(!capture_window_stale(false, 50, height, 20, 0));
    }

    #[test]
    fn capture_is_exhausted_only_when_short_and_nonempty() {
        // capture_lines_for(48, 0) = 68. An alternate-screen agent (Claude Code)
        // yields exactly the 48 visible rows: fewer than requested => exhausted,
        // so the live gate must NOT treat it as stale (the per-frame fork storm).
        let requested = capture_lines_for(48, 0);
        assert_eq!(requested, 68);
        assert!(capture_is_exhausted(48, requested));
        // A main-screen pane returns the full requested window: not exhausted.
        assert!(!capture_is_exhausted(68, requested));
        // Cold cache (zero lines) is not an exhausted pane; it must still capture.
        assert!(!capture_is_exhausted(0, requested));
    }

    #[test]
    fn scroll_exceeds_cache_false_when_buffer_covers_small_scroll() {
        // Cache was captured at scroll=0 with height=30, so
        // capture_lines_for(30, 0) = 30 + 0 + BUFFER(20) = 50 lines.
        // A wheel tick to scroll_offset=3 needs 30 + 3 + 20 = 53, but the
        // existing BUFFER reserve is what we check: the predicate should
        // only trip when `height + scroll + BUFFER > captured_lines`.
        //
        // With captured_lines = 60 (capture returned extra pane history),
        // small scroll increments must NOT force a re-capture.
        let height = 30u16;
        let captured = 60usize;
        assert!(!scroll_exceeds_cache(captured, height, 0));
        assert!(!scroll_exceeds_cache(captured, height, 3));
        assert!(!scroll_exceeds_cache(captured, height, 9));
    }

    #[test]
    fn scroll_exceeds_cache_true_when_scroll_runs_past_captured_window() {
        // Once the requested visible window + BUFFER exceeds captured_lines,
        // the cache can no longer cover the scroll and must be re-captured.
        let height = 30u16;
        let captured = 60usize;
        // height(30) + scroll(20) + BUFFER(20) = 70 > 60 → recapture.
        assert!(scroll_exceeds_cache(captured, height, 20));
    }

    #[test]
    fn scroll_exceeds_cache_true_for_empty_cache() {
        // First render: nothing captured yet, so any request forces capture.
        assert!(scroll_exceeds_cache(0, 30, 0));
    }

    // -- activity_column_padding -------------------------------------------
    //
    // The column lives at `list_width - badge_width - SLOT - MARGIN`; the
    // returned pad_len is what goes between the row prefix and the column
    // to right-align it. None means the row is too wide and the column
    // should be hidden so the title doesn't get clipped.

    #[test]
    fn activity_column_padding_short_title_with_room_to_spare() {
        // 35-col pane, 12-col prefix, no badge: trailing reserves 6 (slot)
        // + 0 (badge) + 1 (margin) = 7, total = 19, pad_len = 35 - 19 = 16.
        assert_eq!(activity_column_padding(12, 35, 0), Some(16));
    }

    #[test]
    fn activity_column_padding_exact_fit_yields_zero_pad() {
        // Prefix ends right where the trailing block begins.
        // list_width(20) - prefix(13) - trailing(7) = 0.
        assert_eq!(activity_column_padding(13, 20, 0), Some(0));
    }

    #[test]
    fn activity_column_padding_one_short_hides_column() {
        // One column over budget: prefix(14) + trailing(7) = 21 > 20.
        assert_eq!(activity_column_padding(14, 20, 0), None);
    }

    #[test]
    fn activity_column_padding_accounts_for_terminal_mode_badge() {
        // " [host]" is 7 chars. trailing = SLOT(6) + 7 + MARGIN(1) = 14.
        // 35 - 14 - prefix(10) = 11.
        assert_eq!(activity_column_padding(10, 35, 7), Some(11));
        // " [container]" is 12 chars. trailing = 6 + 12 + 1 = 19.
        // 35 - 19 - 10 = 6.
        assert_eq!(activity_column_padding(10, 35, 12), Some(6));
    }

    #[test]
    fn activity_column_padding_long_title_with_badge_hides_column() {
        // The badge by itself fits but the column doesn't. The decision
        // is per-row "show the column or not" — the badge gets its own
        // unconditional render path.
        // prefix(20) + slot(6) + badge(12) + margin(1) = 39 > 35.
        assert_eq!(activity_column_padding(20, 35, 12), None);
    }

    #[test]
    fn row_tag_content_fits_within_max_width() {
        // RowTag.rendered() right-pads to max_width via `{:<width$}` —
        // if content ever exceeds max_width the format width is ignored
        // and the bracket span jitters. profile_short_code's documented
        // cap of 4 is the tightest case to spot-check.
        assert!(profile_short_code("forit-backup-extra").len() <= 4);
    }

    #[test]
    fn row_tag_rendered_pads_to_max_width() {
        let short = RowTag {
            content: "fb".to_string(),
            max_width: 4,
        };
        assert_eq!(short.rendered(), "[fb  ]");
        let exact = RowTag {
            content: "forb".to_string(),
            max_width: 4,
        };
        assert_eq!(exact.rendered(), "[forb]");
        let sb = RowTag {
            content: "sb".to_string(),
            max_width: 2,
        };
        assert_eq!(sb.rendered(), "[sb]");
    }

    #[test]
    fn activity_column_padding_narrow_pane_short_title() {
        // Was the regression: a 25-col pane was previously hidden by the
        // old fixed-30 floor, even when there was easily room.
        // prefix(8) + 7 trailing = 15 ≤ 25. Now shows.
        assert_eq!(activity_column_padding(8, 25, 0), Some(10));
    }

    #[test]
    fn activity_column_padding_saturates_on_overflow() {
        // Defensive: prefix near usize::MAX must not wrap. The checked_add
        // returns None which we map to "doesn't fit".
        assert_eq!(activity_column_padding(usize::MAX, 1000, 0), None);
    }

    #[test]
    fn stacked_list_drops_bottom_border() {
        assert!(!PaneLayout::Stacked.list_borders().contains(Borders::BOTTOM));
    }

    #[test]
    fn agent_sidebar_badge_maps_known_and_custom_agents() {
        let cases = [
            ("antigravity", "▲"),
            ("claude", "✻"),
            ("codex", "⬡"),
            ("gemini", "✦"),
            ("opencode", "◈"),
            ("shell", "$"),
            ("custom-long-agent", "◇"),
        ];
        for (tool, expected) in cases {
            let icon = agent_sidebar_badge(tool);
            assert_eq!(icon, expected, "{tool}");
            assert_eq!(
                unicode_width::UnicodeWidthStr::width(icon),
                1,
                "{tool} icon must be 1 cell wide"
            );
        }
        assert_eq!(agent_sidebar_badge("   "), "");
    }

    #[test]
    fn compact_ssh_badge_truncates_cleanly_on_narrow_widths() {
        assert_eq!(
            format_compact_ssh_badge("gpu-box", 30).as_deref(),
            Some(" [ssh:gpu-box]")
        );
        // Tight budget truncates host cleanly without overflowing `max_badge_width`.
        let narrow = format_compact_ssh_badge("very-long-hostname.example.com", 14).unwrap();
        assert!(narrow.starts_with(" [ssh:") && narrow.ends_with(']'));
        assert!(unicode_width::UnicodeWidthStr::width(narrow.as_str()) <= 14);
        // Too narrow for even 1 host cell omits badge instead of mangling.
        assert_eq!(format_compact_ssh_badge("gpu-box", 7), None);
        assert_eq!(format_compact_ssh_badge("   ", 30), None);
    }

    #[test]
    fn compact_remote_folder_preserves_tilde_and_dedupes_title() {
        assert_eq!(compact_remote_folder("~", "dev"), "~");
        assert_eq!(compact_remote_folder("~/app", "dev"), "~/app");
        assert_eq!(
            compact_remote_folder("/srv/work/backend/", "dev"),
            "backend"
        );
        assert_eq!(compact_remote_folder("/srv/work/backend", "backend"), "");
    }

    #[test]
    fn collapsed_list_drops_bottom_border() {
        assert!(!PaneLayout::Collapsed
            .list_borders()
            .contains(Borders::BOTTOM));
    }

    #[test]
    fn side_by_side_list_keeps_bottom_border() {
        assert!(PaneLayout::SideBySide
            .list_borders()
            .contains(Borders::BOTTOM));
    }

    #[test]
    fn stacked_list_keeps_right_border() {
        assert!(PaneLayout::Stacked.list_borders().contains(Borders::RIGHT));
    }

    #[test]
    fn collapsed_list_keeps_right_border() {
        assert!(PaneLayout::Collapsed
            .list_borders()
            .contains(Borders::RIGHT));
    }

    #[test]
    fn side_by_side_list_keeps_right_border() {
        assert!(PaneLayout::SideBySide
            .list_borders()
            .contains(Borders::RIGHT));
    }

    #[test]
    fn preview_always_owns_full_box() {
        for layout in [
            PaneLayout::Collapsed,
            PaneLayout::Stacked,
            PaneLayout::SideBySide,
        ] {
            assert_eq!(layout.preview_borders(), Borders::ALL);
        }
    }

    fn test_group_item(name: &str) -> Item {
        Item::Group {
            path: name.to_string(),
            name: name.to_string(),
            depth: 0,
            collapsed: false,
            session_count: 1,
            profile: Some("test".to_string()),
            archived_at: None,
        }
    }

    fn test_session_item(id: &str) -> Item {
        Item::Session {
            id: id.to_string(),
            depth: 1,
        }
    }

    #[test]
    fn compute_card_scroll_fits_all_items_without_indicators() {
        let items = vec![
            test_group_item("work"),
            test_session_item("s1"),
            test_session_item("s2"),
        ];
        // 1 + 2 + 2 = 5 rows fits in height 5 and height 10.
        assert_eq!(compute_card_scroll(&items, 0, 0, 5), (0, 3, false, false));
        assert_eq!(compute_card_scroll(&items, 2, 1, 10), (0, 3, false, false));
    }

    #[test]
    fn compute_card_scroll_stays_anchored_at_top_on_page_one() {
        let items = vec![
            test_session_item("s0"),
            test_session_item("s1"),
            test_session_item("s2"),
            test_session_item("s3"),
            test_session_item("s4"),
            test_session_item("s5"),
        ];
        // Height 7: 3 sessions (6 rows) + 1 `[more below]` = 7 rows.
        for cursor in 0..=2 {
            let (start, end, above, below) = compute_card_scroll(&items, cursor, 0, 7);
            assert_eq!(start, 0, "cursor={cursor} should stay on page 1");
            assert!(!above);
            assert!(below);
            assert!(cursor < end);
        }
        // Cursor 3 pushes past page 1 and scrolls smoothly.
        let (start, end, above, below) = compute_card_scroll(&items, 3, 0, 7);
        assert!(start > 0);
        assert!(above);
        assert!(below);
        assert!(start <= 3 && 3 < end);
    }

    #[test]
    fn compute_card_scroll_is_sticky_for_any_visible_cursor() {
        let items: Vec<Item> = (0..10)
            .map(|i| test_session_item(&format!("s{i}")))
            .collect();
        // Height 9: page 1 shows s0..s4 (8 rows) + [6 more below] (1 row).
        // Scroll down until cursor=6 is visible in the middle with items both
        // above and below.
        let (start, end, above, below) = compute_card_scroll(&items, 6, 0, 9);
        assert!(start > 0 && above && below);
        assert!(start <= 6 && 6 < end);
        // Selecting ANY already-visible item inside [start..end) must NOT move
        // `start` or `end` (clicking a visible card never shifts the list out
        // from under the mouse pointer).
        for clicked in start..end {
            assert_eq!(
                compute_card_scroll(&items, clicked, start, 9),
                (start, end, above, below),
                "clicking visible item {clicked} in [{start}..{end}) must not jump scroll_start"
            );
        }
        // Navigating one item above `start` scrolls up minimally by 1 item.
        let (up_start, up_end, _, _) = compute_card_scroll(&items, start - 1, start, 9);
        assert_eq!(up_start, start - 1);
        assert!(up_start < start && start - 1 < up_end);
        // Navigating one item past `end` scrolls down minimally to bring it in.
        let (down_start, down_end, _, _) = compute_card_scroll(&items, end, start, 9);
        assert!(down_start > start);
        assert!(down_start <= end && end < down_end);
    }

    #[test]
    fn compute_card_scroll_invariants_across_heights_and_cursors() {
        let items = vec![
            test_group_item("g1"),
            test_session_item("s1"),
            test_session_item("s2"),
            test_session_item("s3"),
            test_group_item("g2"),
            test_session_item("s4"),
            test_session_item("s5"),
            test_session_item("s6"),
        ];
        for height in [1usize, 2, 3, 4, 5, 7, 10] {
            for prev_start in 0..items.len() {
                for cursor in 0..items.len() {
                    let (start, end, above, below) =
                        compute_card_scroll(&items, cursor, prev_start, height);
                    assert!(
                        start <= cursor && cursor < end,
                        "cursor {cursor} must be inside [{start}..{end}) at height {height}, prev_start {prev_start}"
                    );
                    let item_rows: usize = items[start..end].iter().map(sidebar_item_height).sum();
                    let total = item_rows + usize::from(above) + usize::from(below);
                    let cursor_h = sidebar_item_height(&items[cursor]);
                    if height >= cursor_h {
                        assert!(
                            total <= height,
                            "total rows {total} exceeded height {height} (start={start}, end={end}, above={above}, below={below}, cursor={cursor}, prev_start={prev_start})"
                        );
                    }
                }
            }
        }
    }

    #[test]
    fn status_indicators_are_single_cell_bold_and_circle_motif() {
        let theme = crate::tui::styles::load_theme_with_mode("empire", false);
        let now = Utc::now();
        let indicators = [
            ("running", fancy_running_indicator(&now, &theme)),
            ("waiting", fancy_waiting_indicator(&now, &theme)),
            ("starting", fancy_starting_indicator(&now, &theme)),
            ("unread", fancy_unread_indicator(&now, &theme)),
            (
                "idle_fresh",
                fancy_idle_fresh_indicator(
                    &now,
                    Some(now),
                    Some(Duration::from_secs(5)),
                    Duration::from_secs(60),
                    &theme,
                ),
            ),
            ("error", fancy_error_indicator(&now, &theme)),
        ];
        for (label, (glyph, style)) in indicators {
            assert_eq!(
                unicode_width::UnicodeWidthStr::width(glyph),
                1,
                "{label} glyph {glyph:?} must be 1 cell wide"
            );
            assert!(
                style.add_modifier.contains(Modifier::BOLD),
                "{label} indicator must render bold for high visibility"
            );
        }
        for (label, glyph) in [
            ("ICON_IDLE", ICON_IDLE),
            ("ICON_UNREAD", ICON_UNREAD),
            ("ICON_STOPPED", ICON_STOPPED),
            ("ICON_UNKNOWN", ICON_UNKNOWN),
            ("ICON_DORMANT", ICON_DORMANT),
            ("ICON_ERROR", ICON_ERROR),
            ("ICON_DELETING", ICON_DELETING),
        ] {
            assert_eq!(
                unicode_width::UnicodeWidthStr::width(glyph),
                1,
                "{label} glyph {glyph:?} must be 1 cell wide"
            );
        }
        for phase in 0..8u128 {
            let ms = phase * 180;
            let (run_g, run_s) = fancy_running_indicator_at(&now, ms, &theme);
            let (start_g, start_s) = fancy_starting_indicator_at(&now, ms, &theme);
            for (label, glyph, style) in [("running", run_g, run_s), ("starting", start_g, start_s)]
            {
                assert_eq!(unicode_width::UnicodeWidthStr::width(glyph), 1, "{label}");
                assert!(style.add_modifier.contains(Modifier::BOLD), "{label}");
                assert!(
                    !matches!(glyph, "◐" | "◓" | "◑" | "◒"),
                    "{label} must avoid JetBrains Mono missing half-circle fallback glyph {glyph:?}"
                );
            }
        }
        assert_eq!(fancy_unread_indicator(&now, &theme).0, ICON_UNREAD);
    }

    #[test]
    fn slot_intersects_rect_preserves_sidebar_icons_outside_lazygit_popup_and_drops_overlapping() {
        use crate::tui::agent_icons::{AgentIconSlot, ICON_GATO_HERO_ID, ICON_GATO_ID};

        // Centered 90% x 88% lazygit popup on a 120x40 screen starts at x = 6.
        let popup_outer = Rect::new(6, 2, 108, 35);

        let sidebar_left = AgentIconSlot {
            x: 1,
            y: 3,
            icon_id: ICON_GATO_ID,
            highlight: 0,
        };
        let sidebar_indented = AgentIconSlot {
            x: 2,
            y: 5,
            icon_id: ICON_GATO_ID,
            highlight: 2,
        };
        let touching_border = AgentIconSlot {
            x: 5,
            y: 5,
            icon_id: ICON_GATO_ID,
            highlight: 0,
        };
        let inside_popup = AgentIconSlot {
            x: 10,
            y: 10,
            icon_id: ICON_GATO_ID,
            highlight: 0,
        };
        let overlapping_hero = AgentIconSlot {
            x: 40,
            y: 8,
            icon_id: ICON_GATO_HERO_ID,
            highlight: 0,
        };
        let above_popup_hero = AgentIconSlot {
            x: 40,
            y: 0,
            icon_id: ICON_GATO_HERO_ID,
            highlight: 0,
        };

        assert!(
            !slot_intersects_rect(&sidebar_left, popup_outer),
            "sidebar icon at x=1..3 must stay visible outside lazygit popup"
        );
        assert!(
            !slot_intersects_rect(&sidebar_indented, popup_outer),
            "sidebar icon at x=2..4 must stay visible outside lazygit popup"
        );
        assert!(
            slot_intersects_rect(&touching_border, popup_outer),
            "2-col slot at x=5..7 touches popup left border at x=6 and must be dropped"
        );
        assert!(
            slot_intersects_rect(&inside_popup, popup_outer),
            "slot inside popup must be dropped"
        );
        assert!(
            slot_intersects_rect(&overlapping_hero, popup_outer),
            "44x10 hero banner inside popup must be dropped"
        );
        assert!(
            slot_intersects_rect(&above_popup_hero, popup_outer),
            "44x10 hero banner starting at y=0 spans y=0..10 and overlaps popup at y=2"
        );
        assert!(
            !slot_intersects_rect(&inside_popup, Rect::default()),
            "empty popup rect must never drop slots"
        );
    }

    #[test]
    fn paint_chat_envelope_highlights_styles_headers_tasks_and_reply_commands() {
        let theme = crate::tui::styles::load_theme_with_mode("kanagawa-wave", false);
        let area = Rect::new(0, 0, 120, 6);
        let mut buf = Buffer::empty(area);

        let header = r#"[gato chat #12 from "aoe-smooth" (antigravity)]"#;
        let task = r#"[gato chat task — talk to "aoe-smooth"]"#;
        let reply = r#"(Reply by running: gato chat reply 12 "<your reply>" — sender is waiting)"#;
        let reply_short = r#"(Reply with: gato chat reply 15 "<your reply>")"#;
        let ordinary = "cargo test --lib tui::home::render::tests";
        let unicode_row = "❯ 你好 [gato chat #7 reply to #3 from \"后端\" (claude)]";

        buf.set_string(0, 0, header, Style::default());
        buf.set_string(0, 1, task, Style::default());
        buf.set_string(0, 2, reply, Style::default());
        buf.set_string(0, 3, reply_short, Style::default());
        buf.set_string(0, 4, ordinary, Style::default());
        buf.set_string(0, 5, unicode_row, Style::default());

        let expected_tint = chat_header_tint_bg(&theme);
        paint_chat_envelope_highlights(&mut buf, area, &theme);

        // Row 0: `[gato chat #12 from "aoe-smooth" (antigravity)]`
        let seq_col = header.find("#12").unwrap() as u16;
        let peer_col = header.find("\"aoe-smooth\"").unwrap() as u16;
        assert_eq!(buf[(0, 0)].bg, expected_tint);
        assert_eq!(buf[(seq_col, 0)].fg, theme.waiting);
        assert!(buf[(seq_col, 0)].modifier.contains(Modifier::BOLD));
        assert_eq!(buf[(seq_col, 0)].bg, expected_tint);
        assert_eq!(buf[(peer_col + 1, 0)].fg, theme.accent);
        assert!(buf[(peer_col + 1, 0)].modifier.contains(Modifier::BOLD));
        assert_eq!(buf[(peer_col + 1, 0)].bg, expected_tint);
        // Trailing cells after closing `]` remain untouched.
        assert_eq!(buf[(header.len() as u16 + 2, 0)].bg, Color::Reset);

        // Row 1: `[gato chat task — talk to "aoe-smooth"]`
        let task_peer_col =
            unicode_width::UnicodeWidthStr::width(&task[..task.find("\"aoe-smooth\"").unwrap()])
                as u16;
        assert_eq!(buf[(0, 1)].bg, expected_tint);
        assert!(buf[(1, 1)].modifier.contains(Modifier::BOLD));
        assert_eq!(buf[(task_peer_col + 1, 1)].fg, theme.accent);
        assert!(buf[(task_peer_col + 1, 1)]
            .modifier
            .contains(Modifier::BOLD));
        assert_eq!(buf[(task_peer_col + 1, 1)].bg, expected_tint);

        // Row 2: `(Reply by running: gato chat reply 12 "<your reply>" — sender is waiting)`
        let cmd_col = reply.find("gato chat reply").unwrap() as u16;
        let tail_col = unicode_width::UnicodeWidthStr::width(
            &reply[..reply.find("sender is waiting").unwrap()],
        ) as u16;
        assert_eq!(buf[(0, 2)].fg, Color::Reset);
        assert_eq!(buf[(cmd_col, 2)].fg, theme.accent);
        assert!(buf[(cmd_col, 2)].modifier.contains(Modifier::BOLD));
        assert_eq!(buf[(tail_col, 2)].fg, Color::Reset);

        // Row 3: `(Reply with: gato chat reply 15 "<your reply>")`
        let short_cmd_col = reply_short.find("gato chat reply").unwrap() as u16;
        let close_paren_col = reply_short.rfind(')').unwrap() as u16;
        assert_eq!(buf[(short_cmd_col, 3)].fg, theme.accent);
        assert!(buf[(short_cmd_col, 3)].modifier.contains(Modifier::BOLD));
        assert_eq!(buf[(close_paren_col, 3)].fg, Color::Reset);

        // Row 4: ordinary terminal line completely untouched.
        for x in 0..ordinary.len() as u16 {
            assert_eq!(buf[(x, 4)].fg, Color::Reset);
            assert_eq!(buf[(x, 4)].bg, Color::Reset);
            assert!(buf[(x, 4)].modifier.is_empty());
        }

        // Row 5: wide Unicode glyphs before & inside the header preserve alignment
        // and never corrupt continuation cells.
        let prefix_cols =
            unicode_width::UnicodeWidthStr::width(&unicode_row[..unicode_row.find('[').unwrap()])
                as u16;
        let seq7_cols =
            unicode_width::UnicodeWidthStr::width(&unicode_row[..unicode_row.find("#7").unwrap()])
                as u16;
        let seq3_cols =
            unicode_width::UnicodeWidthStr::width(&unicode_row[..unicode_row.find("#3").unwrap()])
                as u16;
        let cjk_peer_cols = unicode_width::UnicodeWidthStr::width(
            &unicode_row[..unicode_row.find("后端").unwrap()],
        ) as u16;
        assert_eq!(buf[(0, 5)].bg, Color::Reset);
        assert_eq!(buf[(prefix_cols, 5)].bg, expected_tint);
        assert_eq!(buf[(seq7_cols, 5)].fg, theme.waiting);
        assert_eq!(buf[(seq3_cols, 5)].fg, theme.waiting);
        assert_eq!(buf[(cjk_peer_cols, 5)].symbol(), "后");
        assert_eq!(buf[(cjk_peer_cols, 5)].fg, theme.accent);
        assert_eq!(buf[(cjk_peer_cols, 5)].bg, expected_tint);
        // Continuation cell of wide CJK char `后` must not be modified or overwritten.
        assert_eq!(buf[(cjk_peer_cols + 1, 5)].fg, Color::Reset);
        assert_eq!(buf[(cjk_peer_cols + 1, 5)].bg, Color::Reset);
    }

    #[test]
    fn paint_chat_envelope_highlights_clamps_out_of_bounds_content_area() {
        let theme = crate::tui::styles::load_theme_with_mode("empire", false);
        let mut buf = Buffer::empty(Rect::new(0, 0, 20, 2));
        buf.set_string(0, 0, "[gato chat #9 from \"你好世界\"]", Style::default());
        // Pass a content_area larger than buf.area — must never panic.
        paint_chat_envelope_highlights(&mut buf, Rect::new(0, 0, 80, 10), &theme);
        assert_eq!(buf[(0, 0)].bg, chat_header_tint_bg(&theme));
    }

    #[test]
    #[serial_test::serial]
    fn sidebar_rows_omit_chat_badges_without_breaking_narrow_widths_or_ssh() {
        use crate::session::{Instance, SshInfo, Storage};
        use crate::tmux::AvailableTools;

        let _guard = crate::session::test_support::isolate_app_dir();
        let _storage = Storage::new_unwatched("test").unwrap();
        let mut view = HomeView::new(
            Some("test".to_string()),
            AvailableTools::with_tools(&["claude"]),
            crate::file_watch::FileWatchService::noop(),
        )
        .unwrap();

        let mut unread_inst = Instance::new("frontend", "/tmp/frontend");
        unread_inst.tool = "claude".to_string();
        let mut active_inst = Instance::new("backend", "/tmp/backend");
        active_inst.tool = "codex".to_string();
        let mut ssh_inst = Instance::new("gpu-dev", "~/app");
        ssh_inst.tool = "antigravity".to_string();
        ssh_inst.ssh_info = Some(SshInfo {
            host: "gpu-box".to_string(),
            user: None,
            port: None,
            extra_ssh_args: None,
            remote_tmux: true,
        });

        let unread_id = unread_inst.id.clone();
        let active_id = active_inst.id.clone();
        let ssh_id = ssh_inst.id.clone();

        view.instances.insert(unread_id.clone(), unread_inst);
        view.instances.insert(active_id.clone(), active_inst);
        view.instances.insert(ssh_id.clone(), ssh_inst);

        let theme = crate::tui::styles::load_theme_with_mode("kanagawa-wave", false);
        let now_ms = now_epoch_ms();
        let now_utc = Utc::now();

        let unread_item = Item::Session {
            id: unread_id,
            depth: 0,
        };
        let active_item = Item::Session {
            id: active_id,
            depth: 0,
        };
        let ssh_item = Item::Session {
            id: ssh_id,
            depth: 0,
        };

        let line_text =
            |line: &Line<'_>| -> String { line.spans.iter().map(|s| s.content.as_ref()).collect() };

        // 1. Compact 1-line rows omit `✦` / `✦N` chat badges cleanly.
        let compact_unread = view.render_item_line(&unread_item, false, false, &theme, 44);
        assert!(
            !line_text(&compact_unread).contains('✦'),
            "compact unread row should not show ✦ badge: {:?}",
            line_text(&compact_unread)
        );
        assert!(compact_unread.width() <= 44);

        let compact_active = view.render_item_line(&active_item, false, false, &theme, 44);
        let active_txt = line_text(&compact_active);
        assert!(
            !active_txt.contains('✦'),
            "compact active row should not show ✦ badge: {active_txt:?}"
        );
        assert!(compact_active.width() <= 44);

        // 2. Compact SSH row omits chat badge and keeps `[ssh:gpu-box]` without overflow.
        let compact_ssh = view.render_item_line(&ssh_item, false, false, &theme, 46);
        let ssh_txt = line_text(&compact_ssh);
        assert!(
            !ssh_txt.contains('✦'),
            "compact SSH row should not show ✦ badge: {ssh_txt:?}"
        );
        assert!(
            ssh_txt.contains("[ssh:gpu-box]"),
            "compact SSH row missing [ssh:gpu-box]: {ssh_txt:?}"
        );
        assert!(compact_ssh.width() <= 46);

        // Narrow compact SSH row still preserves `[ssh:...]` without overflowing.
        let compact_ssh_narrow = view.render_item_line(&ssh_item, false, false, &theme, 24);
        let ssh_narrow_txt = line_text(&compact_ssh_narrow);
        assert!(
            ssh_narrow_txt.contains("[ssh:"),
            "narrow compact SSH row must keep [ssh:...]: {ssh_narrow_txt:?}"
        );
        assert!(compact_ssh_narrow.width() <= 24);

        // 3. Spacious 2-line cards omit `✦` / `✦N` chat badges, exact width, Row 2 preserves SSH.
        let (card_unread_r1, card_unread_r2) = view.render_card_lines(
            &unread_item,
            false,
            false,
            &theme,
            32,
            now_ms,
            now_utc,
            false,
            true,
        );
        assert!(card_unread_r2.is_some());
        let card_unread_txt = line_text(&card_unread_r1);
        assert!(
            !card_unread_txt.contains('✦'),
            "spacious unread card should not show ✦ badge: {card_unread_txt:?}"
        );
        assert_eq!(card_unread_r1.width(), 32);

        let (card_active_r1, _) = view.render_card_lines(
            &active_item,
            false,
            false,
            &theme,
            32,
            now_ms,
            now_utc,
            false,
            true,
        );
        let card_active_txt = line_text(&card_active_r1);
        assert!(
            !card_active_txt.contains('✦'),
            "spacious active card should not show ✦ badge: {card_active_txt:?}"
        );
        assert_eq!(card_active_r1.width(), 32);

        let (card_ssh_r1, card_ssh_r2) = view.render_card_lines(
            &ssh_item, false, false, &theme, 32, now_ms, now_utc, false, true,
        );
        assert!(!line_text(&card_ssh_r1).contains('✦'));
        assert_eq!(card_ssh_r1.width(), 32);
        let ssh_r2_txt = line_text(card_ssh_r2.as_ref().unwrap());
        assert!(
            ssh_r2_txt.contains("ssh:gpu-box"),
            "spacious SSH card Row 2 must keep ssh:gpu-box: {ssh_r2_txt:?}"
        );

        // Ultra-narrow spacious card must never exceed `list_width`.
        for narrow_w in [8u16, 12, 16] {
            let (r1, r2) = view.render_card_lines(
                &unread_item,
                false,
                false,
                &theme,
                narrow_w,
                now_ms,
                now_utc,
                false,
                true,
            );
            assert!(
                r1.width() <= narrow_w as usize,
                "card row 1 overflowed narrow width {narrow_w}: width={}",
                r1.width()
            );
            assert!(
                r2.as_ref().unwrap().width() <= narrow_w as usize,
                "card row 2 overflowed narrow width {narrow_w}"
            );
        }
    }

    #[test]
    #[serial_test::serial]
    fn transient_update_status_toast_does_not_shrink_preview_height() {
        use crate::session::{Instance, Status, Storage};
        use crate::tmux::AvailableTools;
        use ratatui::backend::TestBackend;
        use ratatui::Terminal;

        let _guard = crate::session::test_support::isolate_app_dir();
        let storage = Storage::new_unwatched("test").unwrap();
        let mut inst = Instance::new("alpha", "/tmp/alpha");
        inst.status = Status::Stopped;
        storage
            .update(|insts, _groups| {
                *insts = vec![inst];
                Ok(())
            })
            .unwrap();

        let mut view = HomeView::new(
            Some("test".to_string()),
            AvailableTools::with_tools(&["claude"]),
            crate::file_watch::FileWatchService::noop(),
        )
        .unwrap();
        let theme = crate::tui::styles::load_theme("kanagawa-wave");
        let mut terminal = Terminal::new(TestBackend::new(140, 36)).unwrap();

        terminal
            .draw(|f| {
                view.render(f, f.area(), &theme, None, None, None);
            })
            .unwrap();
        let height_without_toast = view.preview_pane_area.height;
        assert!(height_without_toast > 0);

        terminal
            .draw(|f| {
                view.render(f, f.area(), &theme, None, Some("Reviving session..."), None);
            })
            .unwrap();
        let height_with_toast = view.preview_pane_area.height;
        assert_eq!(
            height_with_toast, height_without_toast,
            "transient update_status toast must not shrink preview_pane_area height"
        );

        let buf = terminal.backend().buffer();
        let bottom_row: String = (0..buf.area.width)
            .map(|c| buf[(c, buf.area.height - 1)].symbol())
            .collect();
        assert!(
            bottom_row.contains("Reviving session..."),
            "transient toast pill should still render on bottom edge, got: {bottom_row:?}"
        );
    }

    #[test]
    #[serial_test::serial]
    fn stopped_session_renders_persisted_snapshot_and_resume_pill() {
        use crate::session::{snapshots, Instance, Status, Storage, TMUX_SESSION_GONE_ERROR};
        use crate::tmux::AvailableTools;
        use ratatui::backend::TestBackend;
        use ratatui::Terminal;

        let _guard = crate::session::test_support::isolate_app_dir();
        let storage = Storage::new_unwatched("test").unwrap();

        let mut with_snap = Instance::new("with-snap", "/tmp/a");
        with_snap.status = Status::Error;
        with_snap.last_error = Some(TMUX_SESSION_GONE_ERROR.to_string());
        let with_snap_id = with_snap.id.clone();

        let mut no_snap = Instance::new("no-snap", "/tmp/b");
        no_snap.status = Status::Error;
        no_snap.last_error = Some(TMUX_SESSION_GONE_ERROR.to_string());
        let no_snap_id = no_snap.id.clone();

        storage
            .update(|insts, _groups| {
                *insts = vec![with_snap, no_snap];
                Ok(())
            })
            .unwrap();
        snapshots::save_session_snapshot(
            &with_snap_id,
            "\x1b[32mAgent:\x1b[0m Saved screen before reboot.\n",
        )
        .unwrap();

        let mut view = HomeView::new(
            Some("test".to_string()),
            AvailableTools::with_tools(&["claude"]),
            crate::file_watch::FileWatchService::noop(),
        )
        .unwrap();
        let theme = crate::tui::styles::load_theme("kanagawa-wave");
        let mut terminal = Terminal::new(TestBackend::new(140, 28)).unwrap();

        // Stopped/gone session with disk snapshot shows last conversation + resume pill.
        view.selected_session = Some(with_snap_id);
        terminal
            .draw(|f| {
                view.render(f, f.area(), &theme, None, None, None);
            })
            .unwrap();
        let buf = terminal.backend().buffer();
        let rendered: String = (0..buf.area.height)
            .map(|r| {
                (0..buf.area.width)
                    .map(|c| buf[(c, r)].symbol())
                    .collect::<String>()
            })
            .collect::<Vec<_>>()
            .join("\n");
        assert!(
            rendered.contains("Saved screen before reboot."),
            "stopped session with snapshot should paint saved text, got:\n{rendered}"
        );
        assert!(
            rendered.contains("Last screen · Enter to resume conversation"),
            "stopped session with snapshot should paint resume pill, got:\n{rendered}"
        );

        // Stopped/gone session with no snapshot falls back to the calm hero card
        // even without clearing `preview_cache` manually (proves no cross-session
        // snapshot leak when switching from a snapshotted session to an unsnapshotted one).
        view.selected_session = Some(no_snap_id);
        view.snapshot_miss_session_id = None;
        terminal
            .draw(|f| {
                view.render(f, f.area(), &theme, None, None, None);
            })
            .unwrap();
        let buf2 = terminal.backend().buffer();
        let rendered2: String = (0..buf2.area.height)
            .map(|r| {
                (0..buf2.area.width)
                    .map(|c| buf2[(c, r)].symbol())
                    .collect::<String>()
            })
            .collect::<Vec<_>>()
            .join("\n");
        assert!(
            rendered2.contains("This session isn't running."),
            "stopped session without snapshot should keep fallback card, got:\n{rendered2}"
        );
        assert!(
            !rendered2.contains("Saved screen before reboot."),
            "unsnapshotted stopped session must never leak prior session snapshot, got:\n{rendered2}"
        );
    }

    #[test]
    #[serial_test::serial]
    fn cold_starting_session_renders_persisted_snapshot_with_resuming_pill() {
        use crate::session::{snapshots, Instance, Status, Storage};
        use crate::tmux::AvailableTools;
        use ratatui::backend::TestBackend;
        use ratatui::Terminal;

        let _guard = crate::session::test_support::isolate_app_dir();
        let storage = Storage::new_unwatched("test").unwrap();

        let mut starting = Instance::new("resuming", "/tmp/resuming");
        starting.status = Status::Starting;
        let starting_id = starting.id.clone();

        storage
            .update(|insts, _groups| {
                *insts = vec![starting];
                Ok(())
            })
            .unwrap();
        snapshots::save_session_snapshot(
            &starting_id,
            "\x1b[32mAgent:\x1b[0m Context from before restart.\n",
        )
        .unwrap();

        let mut view = HomeView::new(
            Some("test".to_string()),
            AvailableTools::with_tools(&["claude"]),
            crate::file_watch::FileWatchService::noop(),
        )
        .unwrap();
        view.selected_session = Some(starting_id);
        let theme = crate::tui::styles::load_theme("kanagawa-wave");
        let mut terminal = Terminal::new(TestBackend::new(140, 24)).unwrap();

        terminal
            .draw(|f| {
                view.render(f, f.area(), &theme, None, None, None);
            })
            .unwrap();
        let buf = terminal.backend().buffer();
        let rendered: String = (0..buf.area.height)
            .map(|r| {
                (0..buf.area.width)
                    .map(|c| buf[(c, r)].symbol())
                    .collect::<String>()
            })
            .collect::<Vec<_>>()
            .join("\n");
        assert!(
            rendered.contains("Context from before restart."),
            "cold-starting session should keep persisted snapshot visible, got:\n{rendered}"
        );
        assert!(
            rendered.contains("Resuming conversation…"),
            "cold-starting session with snapshot should show resuming pill, got:\n{rendered}"
        );
    }

    #[test]
    #[serial_test::serial]
    fn home_view_does_not_arm_live_send_restore_for_deleted_session_and_flushes_on_quit() {
        use crate::session::{
            save_tui_continuity, snapshots, update_app_state, Config, GroupByMode, Instance,
            Status, Storage, TuiContinuityState,
        };
        use crate::tmux::AvailableTools;

        let _guard = crate::session::test_support::isolate_app_dir();
        let storage = Storage::new_unwatched("test").unwrap();

        let mut only = Instance::new("only-session", "/tmp/only");
        only.status = Status::Running;
        let only_id = only.id.clone();

        storage
            .update(|insts, _groups| {
                *insts = vec![only];
                Ok(())
            })
            .unwrap();

        // Use Manual grouping so `flat_items[0]` is `only` directly (no project
        // header), exercising fallback selection onto a different session.
        update_app_state(|state| {
            state.group_by = Some(GroupByMode::Manual);
        })
        .unwrap();

        // Persisted continuity points at a deleted session with live-send active.
        save_tui_continuity(&TuiContinuityState {
            last_selected_session_id: Some("deleted-session-id".to_string()),
            last_active_profile: Some("test".to_string()),
            last_view_mode: Some("agent".to_string()),
            last_live_send_active: true,
            last_preview_size: Some((120, 38)),
        })
        .unwrap();

        let mut view = HomeView::new(
            Some("test".to_string()),
            AvailableTools::with_tools(&["claude"]),
            crate::file_watch::FileWatchService::noop(),
        )
        .unwrap();

        assert_eq!(view.selected_session.as_deref(), Some(only_id.as_str()));
        assert_eq!(
            view.pending_restore_live_send, None,
            "live-send auto-restore must not fire on a fallback row when the saved session vanished"
        );

        // Populate a live preview capture and quit-flush: both continuity and snapshot must persist.
        view.preview_pane_area = Rect::new(0, 0, 132, 42);
        view.preview_cache.store_capture(
            "\x1b[32mLive output:\x1b[0m Saved on TUI quit.\n".to_string(),
            only_id.clone(),
            (132, 42),
        );
        view.flush_continuity_on_quit();

        let reloaded = Config::load().unwrap().app_state.tui_continuity();
        assert_eq!(
            reloaded.last_selected_session_id.as_deref(),
            Some(only_id.as_str())
        );
        assert_eq!(reloaded.last_preview_size, Some((132, 42)));
        assert_eq!(
            snapshots::load_session_snapshot(&only_id).as_deref(),
            Some("\x1b[32mLive output:\x1b[0m Saved on TUI quit.\n")
        );
    }

    #[test]
    #[serial_test::serial]
    fn home_view_restores_continuity_and_preloads_snapshot_before_frame1() {
        use crate::session::{
            save_tui_continuity, snapshots, Instance, Status, Storage, TuiContinuityState,
        };
        use crate::tmux::AvailableTools;

        let _guard = crate::session::test_support::isolate_app_dir();
        let storage = Storage::new_unwatched("test").unwrap();

        let mut first = Instance::new("aaa-first", "/tmp/first");
        first.status = Status::Stopped;
        let mut second = Instance::new("zzz-second", "/tmp/second");
        second.status = Status::Stopped;
        let second_id = second.id.clone();

        storage
            .update(|insts, _groups| {
                *insts = vec![first, second];
                Ok(())
            })
            .unwrap();
        snapshots::save_session_snapshot(
            &second_id,
            "\x1b[36mPrevious turn:\x1b[0m Ready on Frame 1!\n",
        )
        .unwrap();
        save_tui_continuity(&TuiContinuityState {
            last_selected_session_id: Some(second_id.clone()),
            last_active_profile: Some("test".to_string()),
            last_view_mode: Some("agent".to_string()),
            last_live_send_active: true,
            last_preview_size: Some((127, 41)),
        })
        .unwrap();

        let view = HomeView::new(
            Some("test".to_string()),
            AvailableTools::with_tools(&["claude"]),
            crate::file_watch::FileWatchService::noop(),
        )
        .unwrap();

        assert_eq!(
            view.selected_session.as_deref(),
            Some(second_id.as_str()),
            "HomeView::new must restore last_selected_session_id before Frame 1"
        );
        assert_eq!(
            view.pending_restore_live_send.as_deref(),
            Some(second_id.as_str()),
            "HomeView::new must arm pending_restore_live_send when last_live_send_active was true"
        );
        assert!(
            view.preview_cache.is_snapshot
                && view.preview_cache.content.contains("Ready on Frame 1!"),
            "HomeView::new must preload persisted last-screen snapshot before Frame 1"
        );
        assert_eq!(
            view.live_send_boot_size(),
            Some((127, 41)),
            "live_send_boot_size before Frame 1 must fall back to persisted last_preview_size"
        );
    }
}
