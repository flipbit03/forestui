//! Drawing the yes/no confirmation.

use super::{CHROME, Hits, WIDTH, control, dialog};
use crate::modal::ConfirmModal;
use crate::theme;
use crate::ui::widgets;
use ratatui::Frame;
use ratatui::layout::Rect;

pub(super) fn draw(frame: &mut Frame, modal: &ConfirmModal, area: Rect, hits: &mut Hits) {
    let message: Vec<&str> = modal.message.split('\n').collect();
    // The message, gap, buttons, gap, key hints.
    let rect = widgets::centered_rect(WIDTH, CHROME + message.len() as u16 + 6, area);
    // The one destructive-coloured title, so it reads as a warning.
    let mut column = dialog(frame, rect, &modal.title, theme::destructive());

    for line in message {
        column.text(frame, line.to_string(), theme::secondary());
    }
    column.gap();
    // `ConfirmModal::set_focus` reads 0 as Cancel and 1 as Delete.
    column.controls(
        frame,
        hits,
        vec![
            control("Cancel", !modal.confirm_focused, theme::Variant::Normal, 0),
            control(
                modal.action.confirm_label(),
                modal.confirm_focused,
                // "Switch" painted destructive-red would warn against the
                // safe choice — the colour follows what confirming does.
                if modal.action.is_destructive() {
                    theme::Variant::Destructive
                } else {
                    theme::Variant::Primary
                },
                1,
            ),
        ],
        true,
    );
    column.gap();
    column.text(frame, "y confirm · n / Esc cancel", theme::muted());
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::modal::{ConfirmAction, Modal};
    use crate::ui::modals::test_support::{cell_of, index_at, render, render_with_hits};
    use uuid::Uuid;

    #[test]
    fn confirm_shows_the_message_and_both_choices() {
        let modal = Modal::Confirm(ConfirmModal::new(
            "Delete Worktree",
            "Remove wt-one?\nThis cannot be undone.",
            ConfirmAction::DeleteWorktree(Uuid::new_v4()),
        ));
        let screen = render(&modal, 100, 20);
        assert!(screen.contains("Remove wt-one?"), "{screen}");
        assert!(screen.contains("This cannot be undone."), "{screen}");
        assert!(screen.contains("Cancel"), "{screen}");
        assert!(screen.contains("Delete"), "{screen}");
        assert!(screen.contains("y confirm"), "{screen}");
    }

    #[test]
    fn confirm_modal_records_cancel_and_delete() {
        let modal = Modal::Confirm(ConfirmModal::new(
            "Delete Worktree",
            "Remove wt-one?",
            ConfirmAction::DeleteWorktree(Uuid::new_v4()),
        ));
        let (screen, hits) = render_with_hits(&modal, 100, 20);
        // `Modal::set_focus` reads 0 as Cancel and 1 as the destructive choice.
        assert_eq!(
            index_at(&hits, cell_of(&screen, "│ Cancel │")),
            Some(0),
            "{screen}"
        );
        assert_eq!(
            index_at(&hits, cell_of(&screen, "│ Delete │")),
            Some(1),
            "{screen}"
        );
    }
}
