//! Drawing the custom button editor.

use super::{CHROME, Hits, WIDTH, control, dialog};
use crate::modal::EditButtonModal;
use crate::theme;
use crate::ui::widgets;
use ratatui::Frame;
use ratatui::layout::Rect;

pub(super) fn draw(frame: &mut Frame, modal: &EditButtonModal, area: Rect, hits: &mut Hits) {
    // Three labelled fields with a hint each, the error line, gap, buttons.
    let rect = widgets::centered_rect(WIDTH, CHROME + 20, area);
    let mut column = dialog(frame, rect, modal.title(), theme::title());

    column.line(frame, widgets::section("LABEL"));
    column.input(
        frame,
        hits,
        &modal.label,
        modal.focus,
        EditButtonModal::FOCUS_LABEL,
    );
    column.text(
        frame,
        "Shown on the button, next to Claude and YOLO",
        theme::muted(),
    );

    column.line(frame, widgets::section("TAB TAG"));
    column.input(
        frame,
        hits,
        &modal.prefix,
        modal.focus,
        EditButtonModal::FOCUS_PREFIX,
    );
    column.text(
        frame,
        "Drawn dimmed in the tab before the window name, never part of the name. From the label until edited.",
        theme::muted(),
    );

    column.line(frame, widgets::section("COMMAND"));
    column.input(
        frame,
        hits,
        &modal.command,
        modal.focus,
        EditButtonModal::FOCUS_COMMAND,
    );
    column.text(
        frame,
        "Run as-is, with the window name (or resume id) appended.",
        theme::muted(),
    );

    column.text(frame, modal.error.clone(), theme::destructive());
    column.gap();
    column.controls(
        frame,
        hits,
        vec![
            control(
                "Save",
                modal.focus == EditButtonModal::FOCUS_SAVE,
                theme::Variant::Primary,
                EditButtonModal::FOCUS_SAVE,
            ),
            control(
                "Cancel",
                modal.focus == EditButtonModal::FOCUS_CANCEL,
                theme::Variant::Normal,
                EditButtonModal::FOCUS_CANCEL,
            ),
        ],
        true,
    );
}
