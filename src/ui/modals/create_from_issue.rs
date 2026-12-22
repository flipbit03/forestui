//! Drawing the dialog that creates a worktree from an issue.

use super::{CHROME, Hits, WIDTH, checkbox, control, dialog, disabled};
use crate::modal::{CreateFromIssueModal, SPINNER};
use crate::theme;
use crate::ui::widgets;
use ratatui::Frame;
use ratatui::layout::Rect;

pub(super) fn draw(frame: &mut Frame, modal: &CreateFromIssueModal, area: Rect, hits: &mut Hits) {
    // Issue, three labelled fields with a hint each, fetch, checkbox, gap, buttons.
    let rect = widgets::centered_rect(WIDTH, CHROME + 25, area);
    let title = format!("Create Worktree from Issue #{}", modal.issue_number);
    let mut column = dialog(frame, rect, &title, theme::title());

    column.text(frame, modal.issue_title.clone(), theme::muted());

    column.line(frame, widgets::section("Worktree Name"));
    column.input(
        frame,
        hits,
        &modal.name,
        modal.focus,
        CreateFromIssueModal::FOCUS_NAME,
    );
    column.text(
        frame,
        format!("Path: {}", modal.path_preview().display()),
        theme::muted(),
    );

    column.line(frame, widgets::section("Branch Name"));
    column.input(
        frame,
        hits,
        &modal.branch,
        modal.focus,
        CreateFromIssueModal::FOCUS_BRANCH,
    );

    column.line(frame, widgets::section("Base Branch"));
    column.input(
        frame,
        hits,
        &modal.base_branch,
        modal.focus,
        CreateFromIssueModal::FOCUS_BASE,
    );
    // The completion for what is typed so far.
    // Right accepts it, so say so; the row is always reserved to stop the
    // controls below jumping as the user types.
    let hint = match modal.base_suggestion() {
        Some(suggestion) if suggestion != modal.base_branch.value() => {
            format!(" {suggestion}  (→ accepts)")
        }
        _ => String::new(),
    };
    column.text(frame, hint, theme::muted());

    let fetch = if modal.is_fetching {
        SPINNER[modal.spinner_index % SPINNER.len()].to_string()
    } else {
        "Fetch".to_string()
    };
    column.controls(
        frame,
        hits,
        vec![control(
            &fetch,
            modal.focus == CreateFromIssueModal::FOCUS_FETCH,
            theme::Variant::Normal,
            CreateFromIssueModal::FOCUS_FETCH,
        )],
        false,
    );
    column.controls(
        frame,
        hits,
        vec![checkbox(
            "Pull repo before creating",
            modal.pull_first,
            modal.focus == CreateFromIssueModal::FOCUS_PULL,
            CreateFromIssueModal::FOCUS_PULL,
        )],
        false,
    );
    column.gap();

    let create = if modal.can_create() {
        control(
            "Create",
            modal.focus == CreateFromIssueModal::FOCUS_CREATE,
            theme::Variant::Primary,
            CreateFromIssueModal::FOCUS_CREATE,
        )
    } else {
        disabled("Create", CreateFromIssueModal::FOCUS_CREATE)
    };
    column.controls(
        frame,
        hits,
        vec![
            create,
            control(
                "Cancel",
                modal.focus == CreateFromIssueModal::FOCUS_CANCEL,
                theme::Variant::Normal,
                CreateFromIssueModal::FOCUS_CANCEL,
            ),
        ],
        true,
    );
}
