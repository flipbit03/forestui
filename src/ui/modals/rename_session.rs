//! Drawing the session rename dialog.

use super::{CHROME, Hits, WIDTH, control, dialog};
use crate::modal::RenameSessionModal;
use crate::ui::widgets;
use crate::{theme, util};
use ratatui::Frame;
use ratatui::layout::Rect;

pub(super) fn draw(frame: &mut Frame, modal: &RenameSessionModal, area: Rect, hits: &mut Hits) {
    // Label, input, mechanism note, error, gap, buttons.
    let rect = widgets::centered_rect(WIDTH, CHROME + 10, area);
    let mut column = dialog(frame, rect, "Rename Session", theme::title());

    column.line(frame, widgets::section("Session Name"));
    column.input(
        frame,
        hits,
        &modal.name,
        modal.focus,
        RenameSessionModal::FOCUS_NAME,
    );

    // Say which mechanism will run, so a tab renaming itself (live) or the
    // rename waiting for the next prompt is never a surprise.
    let note = match &modal.live_window {
        Some((_, window_name)) => format!(
            "Live session: renames tmux window '{}' too",
            util::truncate(window_name, 30)
        ),
        None => "Stopped session: the name is written to its transcript".to_string(),
    };
    column.text(frame, note, theme::secondary());
    if modal.error.is_empty() {
        column.gap();
    } else {
        column.text(frame, modal.error.clone(), theme::destructive());
    }
    column.gap();
    column.controls(
        frame,
        hits,
        vec![
            control(
                "Save",
                modal.focus == RenameSessionModal::FOCUS_SAVE,
                theme::Variant::Primary,
                RenameSessionModal::FOCUS_SAVE,
            ),
            control(
                "Cancel",
                modal.focus == RenameSessionModal::FOCUS_CANCEL,
                theme::Variant::Normal,
                RenameSessionModal::FOCUS_CANCEL,
            ),
        ],
        true,
    );
}
