//! Drawing the Add Worktree dialog.

use super::{CHROME, Hits, WIDTH, arrow, control, dialog, disabled, option};
use crate::app::Direction;
use crate::modal::AddWorktreeModal;
use crate::ui::widgets;
use crate::ui::widgets::BUTTON_HEIGHT;
use crate::{theme, util};
use ratatui::Frame;
use ratatui::layout::Rect;
use ratatui::style::{Modifier, Style};
use ratatui::text::{Line, Span};

/// Branch-dropdown rows kept on screen.
const DROPDOWN_ROWS: usize = 10;

pub(super) fn draw(frame: &mut Frame, modal: &AddWorktreeModal, area: Rect, hits: &mut Hits) {
    let matches = modal.matches();
    // The dropdown only exists in existing-branch mode: a count line plus rows.
    let dropdown = if modal.new_branch {
        0
    } else {
        matches.len().min(DROPDOWN_ROWS) + 1
    };
    // Repo, label, input, preview, label, toggle, input, error, gap, buttons.
    let rect = widgets::centered_rect(WIDTH, CHROME + 18 + dropdown as u16, area);
    let mut column = dialog(frame, rect, "Add Worktree", theme::title());

    column.text(frame, format!("to {}", modal.repo_name), theme::secondary());
    column.line(frame, widgets::section("Worktree Name"));
    column.input(
        frame,
        hits,
        &modal.name,
        modal.focus,
        AddWorktreeModal::FOCUS_NAME,
    );

    let preview = modal
        .path_preview()
        .map(|path| format!(" {}", path.display()))
        .unwrap_or_default();
    column.text(frame, preview, theme::muted());

    column.line(frame, widgets::section("Branch"));
    // Left/Right switch modes here, so the arrows are literal: they light up
    // only while the toggle holds the focus. Each option *selects* itself
    // rather than toggling the row — Left is "New Branch" and Right is
    // "Existing" whichever is current, so clicking the option that is already
    // active does nothing instead of switching away from it.
    let mode = AddWorktreeModal::FOCUS_MODE;
    let toggle_focused = modal.focus == mode;
    column.controls(
        frame,
        hits,
        vec![
            arrow('◂', Direction::Previous, toggle_focused, mode),
            option("New Branch", modal.new_branch, mode, Direction::Previous),
            option("Existing", !modal.new_branch, mode, Direction::Next),
            arrow('▸', Direction::Next, toggle_focused, mode),
        ],
        false,
    );

    // One input slot either way; only which TextInput fills it depends on
    // the mode.
    let branch_input = if modal.new_branch {
        &modal.branch
    } else {
        &modal.search
    };
    column.input(
        frame,
        hits,
        branch_input,
        modal.focus,
        AddWorktreeModal::FOCUS_BRANCH,
    );
    if !modal.new_branch {
        let query = modal.search.value();
        column.text(
            frame,
            match_count(query, matches.len(), modal.branches.len()),
            theme::muted(),
        );

        // Leave room for the error line, the gap and the buttons below the list.
        let space = column.remaining().saturating_sub(2 + BUTTON_HEIGHT) as usize;
        let visible = DROPDOWN_ROWS.min(space);
        let first = modal.search_index.saturating_sub(visible.saturating_sub(1));
        // The list is one focus stop, so every row carries the same index.
        let results = AddWorktreeModal::FOCUS_RESULTS;
        let focused = modal.focus == results;
        for (offset, (branch, _)) in matches.iter().skip(first).take(visible).enumerate() {
            let selected = first + offset == modal.search_index;
            let style = match (selected, focused) {
                (true, true) => theme::cursor(),
                (true, false) => theme::cursor_unfocused(),
                (false, _) => theme::primary(),
            };
            column.row(
                frame,
                hits,
                branch_line(branch, query, style),
                style,
                results,
                first + offset,
            );
        }
    }

    column.text(frame, modal.error.clone(), theme::destructive());
    column.gap();

    // Create and Cancel close the ring, so their indices follow the mode.
    let create = modal.create_index();
    let cancel = modal.cancel_index();
    let create_control = if modal.can_create() {
        control(
            "Create Worktree",
            modal.focus == create,
            theme::Variant::Primary,
            create,
        )
    } else {
        disabled("Create Worktree", create)
    };
    column.controls(
        frame,
        hits,
        vec![
            create_control,
            control(
                "Cancel",
                modal.focus == cancel,
                theme::Variant::Normal,
                cancel,
            ),
        ],
        true,
    );
}

/// The dropdown's count line.
fn match_count(query: &str, shown: usize, total: usize) -> String {
    if query.trim().is_empty() {
        if shown < total {
            format!("{shown} of {total} branches")
        } else {
            format!("{total} branches")
        }
    } else if shown == 0 {
        "No matches".to_string()
    } else if shown == 1 {
        "1 match".to_string()
    } else {
        format!("{shown} matches")
    }
}

/// One dropdown row with the literal query run highlighted.
fn branch_line(branch: &str, query: &str, style: Style) -> Line<'static> {
    let mut spans = vec![Span::styled(" ", style)];
    // The offsets come from a lowercased copy, so they can land mid-character
    // for exotic casing; fall back to a plain row rather than panicking.
    match util::highlight_range(query, branch)
        .filter(|(start, end)| branch.is_char_boundary(*start) && branch.is_char_boundary(*end))
    {
        Some((start, end)) => {
            spans.push(Span::styled(branch[..start].to_string(), style));
            spans.push(Span::styled(
                branch[start..end].to_string(),
                style.add_modifier(Modifier::BOLD | Modifier::REVERSED),
            ));
            spans.push(Span::styled(branch[end..].to_string(), style));
        }
        None => spans.push(Span::styled(branch.to_string(), style)),
    }
    Line::from(spans)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::app::ModalClick;
    use crate::modal::Modal;
    use crate::ui::modals::test_support::{
        cell_of, index_at, index_click, render, render_with_hits, worktree_modal,
    };

    /// Clicking the mode option that is already active must not switch away
    /// from it. Both segments used to carry the row's Enter, which toggles.
    #[test]
    fn clicking_the_active_mode_option_keeps_it() {
        let modal = worktree_modal(true);
        let (screen, hits) = render_with_hits(&modal, 100, 30);

        let new_branch = index_click(&hits, cell_of(&screen, "New Branch"));
        let existing = index_click(&hits, cell_of(&screen, "Existing"));

        // Left selects "New Branch", Right selects "Existing" — the same key
        // whichever mode is current, so re-clicking the active one is a no-op.
        assert_eq!(
            new_branch,
            Some(ModalClick::Cycle(Direction::Previous)),
            "the New Branch pill does not select New Branch"
        );
        assert_eq!(
            existing,
            Some(ModalClick::Cycle(Direction::Next)),
            "the Existing pill does not select Existing"
        );
    }

    #[test]
    fn add_worktree_dropdown_lists_matching_branches() {
        let Modal::AddWorktree(mut modal) = worktree_modal(false) else {
            panic!("wrong modal");
        };
        modal.search.set_value("main");
        modal.focus = AddWorktreeModal::FOCUS_RESULTS;
        let screen = render(&Modal::AddWorktree(modal), 100, 40);
        // Two of the three branches match "main", so the count line says so.
        assert!(screen.contains("2 matches"), "{screen}");
        assert!(screen.contains("origin/main"), "{screen}");
        assert!(screen.contains("Existing"), "{screen}");
    }

    #[test]
    fn add_worktree_counts_every_branch_with_an_empty_query() {
        let screen = render(&worktree_modal(false), 100, 40);
        assert!(screen.contains("3 branches"), "{screen}");
    }

    #[test]
    fn branch_rows_are_clickable() {
        let (screen, hits) = render_with_hits(&worktree_modal(false), 100, 40);
        // The dropdown is a single focus stop, so every visible row records a
        // region against the results-list index.
        let results = AddWorktreeModal::FOCUS_RESULTS;
        let rows = hits
            .iter()
            .filter(|(_, index, _)| *index == results)
            .count();
        assert_eq!(rows, 3, "one region per visible branch:\n{screen}");
        assert_eq!(
            index_at(&hits, cell_of(&screen, "origin/main")),
            Some(results),
            "{screen}"
        );
    }
}
