//! Drawing the list of custom Claude buttons.

use super::{CHROME, Hits, WIDE, dialog};
use crate::modal::CustomButtonsModal;
use crate::theme;
use crate::ui::widgets;
use ratatui::Frame;
use ratatui::layout::Rect;
use ratatui::text::{Line, Span};

/// Rows the custom-button list may occupy before it starts scrolling.
const BUTTON_LIST_ROWS: usize = 15;
/// Rows one custom-button block takes: label, prefix, command.
const BUTTON_BLOCK: usize = 3;

pub(super) fn draw(frame: &mut Frame, modal: &CustomButtonsModal, area: Rect, hits: &mut Hits) {
    let list_rows = if modal.buttons.is_empty() {
        1
    } else {
        (modal.buttons.len() * BUTTON_BLOCK).min(BUTTON_LIST_ROWS)
    };
    // Intro, gap, the list, gap, help footer.
    let rect = widgets::centered_rect(WIDE, CHROME + list_rows as u16 + 4, area);
    let mut column = dialog(frame, rect, "Custom Claude Buttons", theme::title());

    column.text(
        frame,
        "Order here matches display order in the Claude section.",
        theme::muted(),
    );
    column.gap();

    if modal.buttons.is_empty() {
        column.text(frame, "No buttons yet. Press a to add.", theme::muted());
    } else {
        // Leave the gap and the help footer their rows before filling the list.
        let space = column.remaining().saturating_sub(2) as usize;
        let visible = (space / BUTTON_BLOCK).max(1);
        let first = modal.selected.saturating_sub(visible.saturating_sub(1));
        for (offset, entry) in modal.buttons.iter().skip(first).take(visible).enumerate() {
            let index = first + offset;
            let selected = index == modal.selected;
            let style = if selected {
                theme::cursor()
            } else {
                theme::primary()
            };
            let marker = if selected { "▸" } else { " " };
            let yolo = if entry.is_yolo_style() { " (YOLO)" } else { "" };
            column.row(
                frame,
                hits,
                Line::from(Span::styled(
                    format!("{marker} {}{yolo}", entry.label),
                    style,
                )),
                style,
                index,
                index,
            );
            // The whole three-row block picks the entry, so its description
            // rows are click targets for the same index.
            column.row(
                frame,
                hits,
                Line::from(format!("   tag: {}", entry.prefix)),
                theme::muted(),
                index,
                index,
            );
            column.row(
                frame,
                hits,
                Line::from(format!("   $ {}", entry.command)),
                theme::muted(),
                index,
                index,
            );
        }
    }

    column.gap();
    column.text(
        frame,
        "a add · e/Enter edit · d delete · K/J move · s save · Esc cancel",
        theme::muted(),
    );
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::modal::Modal;
    use crate::ui::modals::test_support::{button, render};

    #[test]
    fn custom_buttons_scroll_to_keep_the_selection_visible() {
        let mut modal = CustomButtonsModal::new(vec![
            button("Alpha"),
            button("Bravo"),
            button("Charlie"),
            button("Delta"),
        ]);
        modal.selected = 3;
        let screen = render(&Modal::CustomButtons(modal), 100, 14);
        assert!(screen.contains("Delta"), "{screen}");
        assert!(screen.contains("(YOLO)"), "{screen}");
        assert!(screen.contains("a add"), "{screen}");
    }
}
