//! Drawing the Add dialog.

use super::{CHROME, Hits, WIDTH, control, dialog};
use crate::modal::{AddKind, AddRepositoryModal};
use crate::theme;
use crate::ui::widgets;
use ratatui::Frame;
use ratatui::layout::Rect;

pub(super) fn draw(frame: &mut Frame, modal: &AddRepositoryModal, area: Rect, hits: &mut Hits) {
    // Label, help, input, status, gap, buttons — plus the Name label and input
    // once the path is a workspace. No import checkbox: existing worktrees
    // are adopted by the reconcile scan, not a one-shot choice.
    let status = modal.evaluate();
    let workspace = status.kind == Some(AddKind::Workspace);
    let height = CHROME + 10 + if workspace { 4 } else { 0 };
    let rect = widgets::centered_rect(WIDTH, height, area);
    let mut column = dialog(frame, rect, "Add", theme::title());

    column.line(frame, widgets::section("Path"));
    column.text(
        frame,
        "A git folder becomes a repository; any other folder, a workspace.",
        theme::muted(),
    );
    column.input(
        frame,
        hits,
        &modal.path,
        modal.focus,
        AddRepositoryModal::FOCUS_PATH,
    );

    let style = if !status.valid && !status.message.is_empty() {
        theme::destructive()
    } else {
        theme::secondary()
    };
    column.text(frame, status.message.clone(), style);
    if workspace {
        column.line(frame, widgets::section("Workspace Name"));
        column.input(
            frame,
            hits,
            &modal.name,
            modal.focus,
            AddRepositoryModal::FOCUS_NAME,
        );
    }
    column.gap();
    let label = match status.kind {
        Some(AddKind::Repository) => "Add Repository",
        Some(AddKind::Workspace) => "Add Workspace",
        None => "Add",
    };
    column.controls(
        frame,
        hits,
        vec![
            control(
                label,
                modal.focus == AddRepositoryModal::FOCUS_ADD,
                theme::Variant::Primary,
                AddRepositoryModal::FOCUS_ADD,
            ),
            control(
                "Cancel",
                modal.focus == AddRepositoryModal::FOCUS_CANCEL,
                theme::Variant::Normal,
                AddRepositoryModal::FOCUS_CANCEL,
            ),
        ],
        true,
    );
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::modal::Modal;
    use crate::ui::modals::test_support::{cell_of, index_at, render, render_with_hits};

    #[test]
    fn add_repository_shows_the_validation_message() {
        let dir = tempfile::tempdir().expect("tempdir");
        let mut modal = AddRepositoryModal::new();
        modal
            .path
            .set_value(dir.path().to_string_lossy().to_string());
        let screen = render(&Modal::AddRepository(modal), 100, 24);
        // A plain folder becomes a workspace, with its Name field shown.
        assert!(screen.contains("Adds a Workspace"), "{screen}");
        assert!(screen.contains("Workspace Name"), "{screen}");
        assert!(screen.contains("Add Workspace"), "{screen}");

        let git = tempfile::tempdir().expect("tempdir");
        std::fs::create_dir(git.path().join(".git")).expect("mkdir");
        let mut modal = AddRepositoryModal::new();
        modal
            .path
            .set_value(git.path().to_string_lossy().to_string());
        let screen = render(&Modal::AddRepository(modal), 100, 24);
        assert!(screen.contains("Adds a Repository"), "{screen}");
        assert!(!screen.contains("Workspace Name"), "{screen}");
        assert!(screen.contains("Add Repository"), "{screen}");
    }

    /// The Name field is a click target only while it is drawn.
    #[test]
    fn the_workspace_name_field_takes_clicks() {
        let dir = tempfile::tempdir().expect("tempdir");
        let mut modal = AddRepositoryModal::new();
        modal
            .path
            .set_value(dir.path().to_string_lossy().to_string());
        let folder = dir
            .path()
            .file_name()
            .map(|n| n.to_string_lossy().to_string())
            .unwrap_or_default();
        modal.name.set_value(folder.clone());
        let add = Modal::AddRepository(modal);
        let (screen, hits) = render_with_hits(&add, 100, 24);
        assert_eq!(
            index_at(&hits, cell_of(&screen, &folder[..folder.len().min(6)])),
            Some(AddRepositoryModal::FOCUS_PATH),
            "the path field shows the folder name first:\n{screen}"
        );
        let (column, row) = cell_of(&screen, "Workspace Name");
        assert_eq!(
            index_at(&hits, (column + 1, row + 2)),
            Some(AddRepositoryModal::FOCUS_NAME),
            "{screen}"
        );
    }
}
