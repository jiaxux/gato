//! Centered confirm/cancel button row used by destructive-confirm dialogs.
//!
//! Used by `confirm`, `delete_options`, and `update_confirm`. The default
//! labels are `[Yes]` / `[No]`; a dialog whose question can't be answered
//! by "Yes" alone passes its own verbs to [`render_buttons`].

use ratatui::prelude::*;
use ratatui::widgets::Paragraph;

use crate::tui::components::hover::paint_hover_bg;
use crate::tui::styles::Theme;

/// Blank cells between the two buttons. Part of the hit-test math, so it
/// stays in lockstep with the rendered row.
const BUTTON_GAP: u16 = 4;

/// Absolute x of the first cell of a `row_width`-cell line rendered with
/// `Paragraph::alignment(Alignment::Center)` into `area`, or `None` when the
/// line doesn't fit (`area.width < row_width`) or `area` has no rows.
///
/// Ratatui's `get_line_offset` centers with `width / 2 - line_width / 2`,
/// which is NOT `(width - line_width) / 2`: the two disagree by a cell
/// whenever the row is odd and the area even (a 13-cell "[Yes]    [No]" in a
/// 48-wide dialog, say). Every dialog that hit-tests a centered button row
/// derives its rects from this so they land on the glyphs the user sees and
/// a click on the last bracket registers.
pub fn centered_row_x(area: Rect, row_width: u16) -> Option<u16> {
    if area.width < row_width || area.height == 0 {
        return None;
    }
    Some(area.x + (area.width / 2).saturating_sub(row_width / 2))
}

/// Hit-rects for a centered row of buttons separated by `gap` blank cells:
/// `widths[i]` is the cell width of button `i`, and `prefix` cells of
/// non-button text (e.g. a leading space) precede the first button. Returns
/// one rect per button, or all `Rect::default()` when the row doesn't fit
/// (see [`centered_row_x`]).
pub fn centered_button_rects<const N: usize>(
    area: Rect,
    prefix: u16,
    widths: [u16; N],
    gap: u16,
) -> [Rect; N] {
    let total = prefix
        .saturating_add(widths.iter().fold(0u16, |acc, w| acc.saturating_add(*w)))
        .saturating_add(gap.saturating_mul(N.saturating_sub(1) as u16));
    let mut rects = [Rect::default(); N];
    let Some(mut x) = centered_row_x(area, total) else {
        return rects;
    };
    x += prefix;
    for (rect, w) in rects.iter_mut().zip(widths) {
        *rect = Rect::new(x, area.y, w, 1);
        x = x.saturating_add(w).saturating_add(gap);
    }
    rects
}

/// Render a centered `[Yes]    [No]` row. See [`render_buttons`]; this is
/// the default-label spelling of it.
pub fn render_yes_no(
    frame: &mut Frame,
    area: Rect,
    theme: &Theme,
    yes_focused: bool,
    hovered: Option<Rect>,
) -> (Rect, Rect) {
    render_buttons(frame, area, theme, ("Yes", "No"), yes_focused, hovered)
}

/// Render a centered `[<yes>]    [<no>]` row. The confirm button uses
/// `theme.error`, the cancel button `theme.running`; the unfocused one uses
/// `theme.dimmed`. When `hovered` is one of the returned button rects, it
/// gets a `theme.selection` background, the same highlight rows get
/// elsewhere in the TUI; callers pass the rect a `HoverState` resolved from
/// the last frame's `(yes_rect, no_rect)`. Returns `(yes_rect, no_rect)`
/// covering the visible glyphs, so callers that want mouse-clickable
/// buttons can hit-test the same cells the user sees. Both rects collapse
/// to zero-width if the row doesn't fit in `area` (a degenerate render the
/// caller can ignore).
pub fn render_buttons(
    frame: &mut Frame,
    area: Rect,
    theme: &Theme,
    labels: (&str, &str),
    yes_focused: bool,
    hovered: Option<Rect>,
) -> (Rect, Rect) {
    let yes_style = if yes_focused {
        Style::default().fg(theme.error).bold()
    } else {
        Style::default().fg(theme.dimmed)
    };
    let no_style = if yes_focused {
        Style::default().fg(theme.dimmed)
    } else {
        Style::default().fg(theme.running).bold()
    };
    let yes_text = format!("[{}]", labels.0);
    let no_text = format!("[{}]", labels.1);
    let line = Line::from(vec![
        Span::styled(yes_text.clone(), yes_style),
        Span::raw(" ".repeat(BUTTON_GAP as usize)),
        Span::styled(no_text.clone(), no_style),
    ]);
    frame.render_widget(Paragraph::new(line).alignment(Alignment::Center), area);

    // Labels are ASCII verbs, so a char count is the cell count.
    let yes_width = yes_text.chars().count() as u16;
    let no_width = no_text.chars().count() as u16;
    let row_width = yes_width + BUTTON_GAP + no_width;
    let Some(yes_x) = centered_row_x(area, row_width) else {
        return (Rect::default(), Rect::default());
    };
    let no_x = yes_x + yes_width + BUTTON_GAP;
    let yes_rect = Rect::new(yes_x, area.y, yes_width, 1);
    let no_rect = Rect::new(no_x, area.y, no_width, 1);

    if let Some(rect) = hovered.filter(|r| *r == yes_rect || *r == no_rect) {
        paint_hover_bg(frame, rect, theme.selection);
    }

    (yes_rect, no_rect)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tui::styles::load_theme;
    use ratatui::backend::TestBackend;
    use ratatui::Terminal;

    /// The returned hit-rects must cover the glyphs actually drawn, for
    /// default and custom labels alike: a rect that drifts from its label
    /// makes a click on `[Cancel]` fire the confirm.
    #[test]
    fn hit_rects_cover_the_rendered_labels() {
        let theme = load_theme("empire");
        // Odd and even row widths, so the centering division is exercised
        // both with and without a remainder.
        for width in [40, 41] {
            for labels in [("Yes", "No"), ("Delete", "Cancel")] {
                let backend = TestBackend::new(width, 3);
                let mut terminal = Terminal::new(backend).unwrap();
                let mut rects = (Rect::default(), Rect::default());
                terminal
                    .draw(|f| {
                        rects = render_buttons(f, f.area(), &theme, labels, false, None);
                    })
                    .unwrap();
                let buf = terminal.backend().buffer().clone();

                let read = |rect: Rect| -> String {
                    (rect.x..rect.x + rect.width)
                        .map(|x| buf[(x, rect.y)].symbol())
                        .collect()
                };
                assert_eq!(read(rects.0), format!("[{}]", labels.0), "width {width}");
                assert_eq!(read(rects.1), format!("[{}]", labels.1), "width {width}");
            }
        }
    }

    /// Render the row twice: first to learn the button rects, then with
    /// the `[No]` rect marked hovered. Assert the cells under "[No]" pick
    /// up the selection background while "[Yes]" keeps the default.
    #[test]
    fn hovered_button_gets_selection_background() {
        let theme = load_theme("empire");
        let backend = TestBackend::new(40, 3);
        let mut terminal = Terminal::new(backend).unwrap();

        let mut rects = (Rect::default(), Rect::default());
        terminal
            .draw(|f| {
                rects = render_yes_no(f, f.area(), &theme, false, None);
            })
            .unwrap();
        let (yes_rect, no_rect) = rects;

        terminal
            .draw(|f| {
                render_yes_no(f, f.area(), &theme, false, Some(no_rect));
            })
            .unwrap();
        let buf = terminal.backend().buffer().clone();

        assert_eq!(
            buf[(no_rect.x, no_rect.y)].bg,
            theme.selection,
            "hovered [No] should carry the selection background"
        );
        assert_ne!(
            buf[(yes_rect.x, yes_rect.y)].bg,
            theme.selection,
            "unhovered [Yes] should keep its default background"
        );
    }

    #[test]
    fn centered_button_rects_match_ratatui_center_across_odd_and_even_widths() {
        for area_width in 32u16..=66 {
            for (prefix, labels, gap) in [
                (0u16, ["[Enable]", "[Not now]"], 4u16), // 21 cells (odd)
                (2u16, ["[Accept (y)]", "[Cancel (Esc)]"], 4u16), // 32 cells (even)
                (0u16, ["[Re-check]", "[Quit]"], 4u16),  // 20 cells (even)
            ] {
                let backend = TestBackend::new(area_width, 1);
                let mut terminal = Terminal::new(backend).unwrap();
                let widths = [labels[0].len() as u16, labels[1].len() as u16];
                let mut rects = [Rect::default(); 2];
                terminal
                    .draw(|f| {
                        let area = f.area();
                        let line = Line::from(vec![
                            Span::raw(" ".repeat(prefix as usize)),
                            Span::raw(labels[0]),
                            Span::raw(" ".repeat(gap as usize)),
                            Span::raw(labels[1]),
                        ]);
                        f.render_widget(Paragraph::new(line).alignment(Alignment::Center), area);
                        rects = centered_button_rects(area, prefix, widths, gap);
                    })
                    .unwrap();
                let buf = terminal.backend().buffer().clone();
                let read = |r: Rect| -> String {
                    (r.x..r.x + r.width)
                        .map(|x| buf[(x, r.y)].symbol())
                        .collect()
                };
                assert_eq!(read(rects[0]), labels[0], "area_width={area_width}");
                assert_eq!(read(rects[1]), labels[1], "area_width={area_width}");
            }
        }
    }

    #[test]
    fn centered_button_rects_returns_default_when_height_zero_or_too_narrow() {
        assert_eq!(centered_row_x(Rect::new(0, 0, 50, 0), 10), None);
        assert_eq!(centered_row_x(Rect::new(0, 0, 9, 1), 10), None);
        assert_eq!(
            centered_button_rects(Rect::new(2, 3, 50, 0), 0, [8, 9], 4),
            [Rect::default(); 2]
        );
        assert_eq!(
            centered_button_rects(Rect::new(2, 3, 10, 1), 0, [8, 9], 4),
            [Rect::default(); 2]
        );
    }
}
