//! Drawing the tab separator and colour pickers.

use super::{CHROME, Hits, dialog};
use crate::app::ModalClick;
use crate::modal::{TabPickerKind, TabPickerModal};
use crate::theme;
use crate::ui::widgets;
use ratatui::Frame;
use ratatui::layout::Rect;
use ratatui::text::{Line, Span};
use ratatui::widgets::Paragraph;

pub(super) fn draw(frame: &mut Frame, modal: &TabPickerModal, area: Rect, hits: &mut Hits) {
    let presets = modal.kind.presets();
    let title = match modal.kind {
        TabPickerKind::Separator => "Tab Separator",
        TabPickerKind::Colour => "Tab Separator Colour",
    };
    // The rows, the custom input and its error line, a gap, the help.
    let rect = widgets::centered_rect(52, CHROME + modal.len() as u16 + 3 + 1 + 1 + 1, area);
    let mut column = dialog(frame, rect, title, theme::title());
    let on_custom = modal.index == modal.custom_row();
    // Each row draws its candidate the way the tab would: a separator in the
    // chosen colour, a colour on the chosen separator (a bar when that is a
    // blank, which no colour would show).
    let sample = |value: &str| -> (String, Option<ratatui::style::Color>) {
        match modal.kind {
            TabPickerKind::Separator => (value.to_string(), theme::tmux_colour(&modal.colour)),
            TabPickerKind::Colour => {
                let shown = if modal.separator == " " {
                    "|"
                } else {
                    modal.separator.as_str()
                };
                (shown.to_string(), theme::tmux_colour(value))
            }
        }
    };
    let custom_value = modal.custom.value();
    let rows = presets
        .iter()
        .map(|(label, value)| (label.to_string(), Some(value.to_string())))
        .chain(std::iter::once((
            "custom…".to_string(),
            modal
                .kind
                .error(custom_value)
                .is_none()
                .then(|| custom_value.to_string()),
        )));
    for (row, (label, value)) in rows.enumerate() {
        let Some(line_rect) = column.take(1) else {
            break;
        };
        let selected = row == modal.index;
        let row_style = if selected {
            theme::cursor()
        } else {
            theme::secondary()
        };
        let width = (line_rect.width as usize).saturating_sub(6);
        let mut spans = vec![
            Span::styled(if selected { " ▸ " } else { "   " }.to_string(), row_style),
            Span::styled(format!("{label:<width$}"), row_style),
        ];
        if let Some(value) = value {
            let (text, colour) = sample(&value);
            spans.push(Span::styled(
                text,
                colour.map_or(row_style, |c| row_style.fg(c)),
            ));
        }
        frame.render_widget(Paragraph::new(Line::from(spans)), line_rect);
        // A preset row commits on click, as Enter does; the custom row only
        // takes the focus — committing it would submit whatever the input
        // holds before anything was typed.
        let click = if row == modal.custom_row() {
            ModalClick::Focus
        } else {
            ModalClick::Activate
        };
        hits.push((line_rect, row, click));
    }
    if let Some(input_rect) = column.take(3) {
        modal.custom.render(frame, input_rect, on_custom);
        hits.push((input_rect, modal.custom_row(), ModalClick::Focus));
    }
    column.text(frame, modal.error.clone(), theme::destructive());
    column.gap();
    column.text(
        frame,
        "↑/↓ choose · Enter apply · Esc cancel",
        theme::muted(),
    );
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::modal::{Modal, SettingsModal};
    use crate::models::Settings;
    use crate::services::tmux_status as ts;
    use crate::ui::modals::test_support::{
        cell_of, index_at, index_click, render, render_with_hits,
    };

    /// The pickers draw every preset and a custom input, record a click per
    /// row — a preset commits, the custom row only focuses — and show why a
    /// custom value is refused.
    #[test]
    fn the_tab_pickers_draw_presets_and_a_custom_input() {
        let settings = SettingsModal::new(&Settings::default());
        let mut picker = TabPickerModal::new(TabPickerKind::Separator, &settings);
        assert_eq!(picker.index, 1, "opens on the current preset (pipe)");
        picker.select(picker.custom_row());
        picker.error = "must be one character".into();
        let wrapped = Modal::TabPicker(Box::new(picker));
        let (screen, hits) = render_with_hits(&wrapped, 100, 40);
        for (label, _) in ts::SEPARATORS {
            assert!(screen.contains(label), "{label}:\n{screen}");
        }
        assert!(screen.contains("must be one character"), "{screen}");
        let at = cell_of(&screen, "heavy bar");
        assert_eq!(index_at(&hits, at), Some(3));
        assert_eq!(index_click(&hits, at), Some(ModalClick::Activate));
        let at = cell_of(&screen, "custom…");
        assert_eq!(index_click(&hits, at), Some(ModalClick::Focus));

        let colours = Modal::TabPicker(Box::new(TabPickerModal::new(
            TabPickerKind::Colour,
            &settings,
        )));
        let screen = render(&colours, 100, 40);
        for (label, _) in ts::SEPARATOR_COLOURS {
            assert!(screen.contains(label), "{label}:\n{screen}");
        }
    }
}
