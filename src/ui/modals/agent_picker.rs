//! Drawing the spinner style and speed pickers.

use super::{CHROME, Hits, dialog};
use crate::app::ModalClick;
use crate::theme;
use crate::ui::widgets;
use ratatui::Frame;
use ratatui::layout::Rect;
use ratatui::text::{Line, Span};
use ratatui::widgets::Paragraph;

pub(super) fn draw(
    frame: &mut Frame,
    modal: &crate::modal::AgentPickerModal,
    area: Rect,
    hits: &mut Hits,
) {
    use crate::agent_status::{Indicator, SPEEDS_MS, SPINNERS, frame_at, spinner};
    use crate::modal::AgentPickerKind;

    let rows = modal.len();
    let title = match modal.kind {
        AgentPickerKind::Style => "Spinner Style",
        AgentPickerKind::Speed => "Spinner Speed",
    };
    let rect = widgets::centered_rect(48, CHROME + rows as u16 + 2, area);
    let mut column = dialog(frame, rect, title, theme::title());
    let now = crate::util::epoch_ms();

    for row in 0..rows {
        let Some(line_rect) = column.take(1) else {
            break;
        };
        // Every row animates with its own candidate, so the list compares
        // the options side by side as they will actually move.
        let (candidate, speed, label, strip) = match modal.kind {
            AgentPickerKind::Style => {
                let candidate = &SPINNERS[row];
                (
                    candidate,
                    modal.speed_ms,
                    candidate.name.to_string(),
                    candidate.frames.concat(),
                )
            }
            AgentPickerKind::Speed => {
                let candidate = spinner(modal.spinner);
                (
                    candidate,
                    SPEEDS_MS[row],
                    format!("{} ms", SPEEDS_MS[row]),
                    String::new(),
                )
            }
        };
        let glyph = Indicator::Working.glyph(candidate, frame_at(now, speed));
        let selected = row == modal.index;
        let row_style = if selected {
            theme::cursor()
        } else {
            theme::secondary()
        };
        let width = (line_rect.width as usize).saturating_sub(7);
        let text = if strip.is_empty() {
            format!("{label:<width$}")
        } else {
            let pad = width.saturating_sub(strip.chars().count() + 1);
            format!("{label:<pad$} {strip}")
        };
        let line = Line::from(vec![
            Span::styled(if selected { " ▸ " } else { "   " }.to_string(), row_style),
            Span::styled(glyph.to_string(), row_style.fg(theme::active().warning)),
            Span::styled("  ", row_style),
            Span::styled(text, row_style),
        ]);
        frame.render_widget(Paragraph::new(line), line_rect);
        hits.push((line_rect, row, ModalClick::Activate));
    }
    column.gap();
    column.text(
        frame,
        "↑/↓ choose · Enter apply · Esc cancel",
        theme::muted(),
    );
}
