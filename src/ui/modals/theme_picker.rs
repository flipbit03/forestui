//! Drawing the theme picker.

use super::{CHROME, Hits, dialog};
use crate::app::ModalClick;
use crate::modal::ThemePickerModal;
use crate::theme;
use crate::ui::widgets;
use ratatui::Frame;
use ratatui::layout::Rect;
use ratatui::text::{Line, Span};
use ratatui::widgets::Paragraph;

/// Theme rows kept on screen at once; the list scrolls around the highlight.
const THEME_ROWS: usize = 14;

pub(super) fn draw(frame: &mut Frame, modal: &ThemePickerModal, area: Rect, hits: &mut Hits) {
    let themes = crate::theme::THEMES;
    // Deliberately narrow: the app behind the dialog is the preview, so the
    // dialog covers as little of it as a readable list allows.
    let rect = widgets::centered_rect(44, CHROME + THEME_ROWS.min(themes.len()) as u16 + 2, area);
    let mut column = dialog(frame, rect, "Theme", theme::title());

    // The window is sized from the rows that actually fit — `centered_rect`
    // clamps the dialog on a short terminal, and a window computed from the
    // ideal height would scroll the highlighted row right out of the box.
    let rows = (column.remaining().saturating_sub(2) as usize)
        .min(THEME_ROWS)
        .min(themes.len())
        .max(1);

    // Keep the highlight centred while the window stays inside the list.
    let first = modal
        .index
        .saturating_sub(rows / 2)
        .min(themes.len().saturating_sub(rows));

    for (row, candidate) in themes.iter().enumerate().skip(first).take(rows) {
        let Some(line_rect) = column.take(1) else {
            break;
        };
        let selected = row == modal.index;
        let row_style = if selected {
            theme::cursor()
        } else {
            theme::secondary()
        };
        // The swatch shows each candidate's accent without applying it, so the
        // list itself hints at what a row would look like before it is chosen.
        let swatch_style = row_style.fg(candidate.accent);
        let name = format!(
            "{:<width$}",
            candidate.name,
            width = (line_rect.width as usize).saturating_sub(5)
        );
        let line = Line::from(vec![
            Span::styled(if selected { " ▸ " } else { "   " }.to_string(), row_style),
            Span::styled("●", swatch_style),
            Span::styled(" ", row_style),
            Span::styled(name, row_style),
        ]);
        frame.render_widget(Paragraph::new(line), line_rect);
        // A click selects the row — which previews it — and commits, the way
        // Enter does from the keyboard.
        hits.push((line_rect, row, ModalClick::Activate));
    }
    column.gap();
    column.text(
        frame,
        "↑/↓ preview · Enter apply · Esc revert",
        theme::muted(),
    );
}
