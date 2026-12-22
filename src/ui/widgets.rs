//! Small building blocks the panes and modals share.

use crate::text_input::TextInput;
use crate::theme;
use ratatui::Frame;
use ratatui::layout::Rect;
use ratatui::style::{Color, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, Borders, Clear, Paragraph};

/// Render a text field into `area`, drawing a block whose border shows focus.
pub fn text_input(frame: &mut Frame, input: &TextInput, area: Rect, focused: bool) {
    let border_style = if focused {
        theme::border_focused()
    } else {
        theme::border()
    };
    let block = Block::default()
        .borders(Borders::ALL)
        .border_style(border_style);
    let inner = block.inner(area);
    frame.render_widget(block, area);

    // The placeholder stays visible while the field is focused and empty:
    // it is the only hint of what the
    // field wants.
    let line = if input.is_empty() {
        Line::from(Span::styled(input.placeholder.clone(), theme::muted()))
    } else {
        Line::from(Span::styled(input.value().to_string(), theme::primary()))
    };
    frame.render_widget(Paragraph::new(line), inner);

    if focused && inner.width > 0 {
        let offset = (input.cursor() as u16).min(inner.width.saturating_sub(1));
        frame.set_cursor_position((inner.x + offset, inner.y));
    }
}

/// Render a label/value line with a section-header style label.
pub fn section(title: &str) -> Line<'static> {
    Line::from(Span::styled(title.to_string(), theme::section_header()))
}

/// Render a modal's box, returning the inner area to draw into.
///
/// The dialog is raised off the page and keeps the resting border colour. It never
/// takes the focus accent: a dialog is always the focused thing, so an accent
/// border there would say nothing and compete with the button that has one.
pub fn framed(frame: &mut Frame, area: Rect, title: &str) -> Rect {
    boxed(
        frame,
        area,
        title,
        theme::border(),
        theme::active().bg_elevated,
    )
}

fn boxed(frame: &mut Frame, area: Rect, title: &str, border_style: Style, bg: Color) -> Rect {
    let mut block = Block::default()
        .borders(Borders::ALL)
        .border_style(border_style)
        .style(Style::default().bg(bg));
    // An empty title means "no title in the border" — the modals put theirs on
    // the first content row instead, and a `" "` title would punch a hole in
    // the top border.
    if !title.is_empty() {
        block = block.title(Span::styled(format!(" {title} "), theme::title()));
    }
    let inner = block.inner(area);
    frame.render_widget(Clear, area);
    frame.render_widget(block, area);
    inner
}

/// Rows a [`button_box`] occupies.
pub use crate::modal::BUTTON_HEIGHT;
/// Narrowest a button may render.
const BUTTON_MIN_WIDTH: u16 = 10;

/// Rendered width of a [`button_box`]: the label padded a cell either side plus
/// the two border cells, never under the minimum. Measured rather than
/// counted, because a label can hold a glyph that is not one cell wide.
pub fn button_box_width(label: &str) -> u16 {
    boxed_width(label, BUTTON_MIN_WIDTH)
}

/// [`button_box_width`] with an explicit minimum. The detail pane's controls
/// pass 0: their boxes hug the label, which is how that pane laid out from the
/// start and what the committed sweep baselines show.
pub fn boxed_width(label: &str, min_width: u16) -> u16 {
    let label = u16::try_from(Span::raw(label).width()).unwrap_or(u16::MAX);
    label.saturating_add(4).max(min_width)
}

/// The three rows of a bordered button, in the order they are drawn. The fill
/// runs under the border cells too. A label the minimum width has padded out is
/// centred.
pub fn button_box(label: &str, border: Style, text: Style) -> [Vec<Span<'static>>; 3] {
    boxed_rows(label, border, text, BUTTON_MIN_WIDTH)
}

/// [`button_box`] with an explicit minimum width; see [`boxed_width`].
pub fn boxed_rows(
    label: &str,
    border: Style,
    text: Style,
    min_width: u16,
) -> [Vec<Span<'static>>; 3] {
    let inner = boxed_width(label, min_width).saturating_sub(2) as usize;
    let pad = inner.saturating_sub(Span::raw(label).width());
    let left = pad / 2;
    let edge = |left: char, right: char| {
        vec![Span::styled(
            format!("{left}{}{right}", "─".repeat(inner)),
            border,
        )]
    };
    [
        edge('┌', '┐'),
        vec![
            Span::styled("│", border),
            Span::styled(
                format!("{}{label}{}", " ".repeat(left), " ".repeat(pad - left)),
                text,
            ),
            Span::styled("│", border),
        ],
        edge('└', '┘'),
    ]
}

/// Centre a fixed-size rect inside `area`, clamped to the available space.
///
/// The clamp leaves a margin rather than running to the very edge:
/// a dialog flush against both sides
/// stops reading as a dialog.
pub fn centered_rect(width: u16, height: u16, area: Rect) -> Rect {
    let w = width
        .min(area.width.saturating_mul(95) / 100)
        .max(1)
        .min(area.width);
    let h = height
        .min(area.height.saturating_mul(95) / 100)
        .max(1)
        .min(area.height);
    Rect {
        x: area.x + (area.width.saturating_sub(w)) / 2,
        y: area.y + (area.height.saturating_sub(h)) / 2,
        width: w,
        height: h,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn placeholder_shows_while_focused_and_empty() {
        use ratatui::Terminal;
        use ratatui::backend::TestBackend;

        let input = TextInput::new("").with_placeholder("Enter path...");
        for focused in [true, false] {
            let mut terminal = Terminal::new(TestBackend::new(40, 3)).expect("terminal");
            terminal
                .draw(|frame| text_input(frame, &input, frame.area(), focused))
                .expect("draw");
            let screen: String = terminal
                .backend()
                .buffer()
                .content
                .iter()
                .map(|cell| cell.symbol())
                .collect();
            assert!(
                screen.contains("Enter path..."),
                "placeholder missing when focused={focused}"
            );
        }

        // Once there is a value, the value wins.
        let typed = TextInput::new("/tmp").with_placeholder("Enter path...");
        let mut terminal = Terminal::new(TestBackend::new(40, 3)).expect("terminal");
        terminal
            .draw(|frame| text_input(frame, &typed, frame.area(), true))
            .expect("draw");
        let screen: String = terminal
            .backend()
            .buffer()
            .content
            .iter()
            .map(|cell| cell.symbol())
            .collect();
        assert!(screen.contains("/tmp"));
        assert!(!screen.contains("Enter path..."));
    }

    #[test]
    fn centered_rect_clamps_to_area() {
        let area = Rect::new(0, 0, 40, 10);

        // Oversized: clamped, but with a margin so it still reads as a dialog
        // rather than running edge to edge.
        let r = centered_rect(80, 30, area);
        assert_eq!(r.width, 38);
        assert_eq!(r.height, 9);
        // Horizontal margin is what stops it reading as a full-width pane; a
        // one-row vertical gap rounds away and does not matter.
        assert!(r.x > 0, "no margin left around the dialog");

        // Fits: placed exactly, centred.
        let r = centered_rect(20, 4, area);
        assert_eq!((r.x, r.y, r.width, r.height), (10, 3, 20, 4));

        // Degenerate areas must still produce something drawable.
        let tiny = centered_rect(80, 30, Rect::new(0, 0, 1, 1));
        assert_eq!((tiny.width, tiny.height), (1, 1));
    }
}
