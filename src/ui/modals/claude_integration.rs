//! Drawing the Claude integration dialog.

use super::{CHROME, Hits, WIDTH, control, dialog};
use crate::modal::ClaudeIntegrationModal;
use crate::theme;
use crate::ui::widgets;
use ratatui::Frame;
use ratatui::layout::Rect;

pub(super) fn draw(frame: &mut Frame, modal: &ClaudeIntegrationModal, area: Rect, hits: &mut Hits) {
    use crate::services::claude_plugin::{self, Status};

    let names = claude_plugin::asset_names();
    let drifted = match &modal.status {
        Status::Drifted(files) => files.len(),
        _ => 0,
    };
    let height = CHROME
        + 14
        + names.len() as u16
        + drifted as u16
        + modal.message.is_some() as u16
        + if claude_plugin::jq_available() { 0 } else { 3 };
    let rect = widgets::centered_rect(WIDTH, height, area);
    let mut column = dialog(frame, rect, "Claude Integration", theme::primary());

    column.text(
        frame,
        "Keeps each session and its tmux tab under one name (rename either and".to_string(),
        theme::secondary(),
    );
    column.text(
        frame,
        "the other follows), and reports where every session is running, so".to_string(),
        theme::secondary(),
    );
    column.text(
        frame,
        "cards show live badges even for sessions started outside forestui.".to_string(),
        theme::secondary(),
    );
    column.gap();
    column.text(frame, modal.status.label(), theme::primary());
    if let Status::Drifted(files) = &modal.status {
        for file in files {
            column.text(frame, format!("  edited: {file}"), theme::muted());
        }
    }
    if let Some(message) = &modal.message {
        column.text(frame, message.clone(), theme::muted());
    }
    column.gap();
    // Said plainly, because "installs a plugin" is the part that deserves to
    // be specific: this writes one directory and nothing else.
    column.text(
        frame,
        "Installs a Claude Code plugin. Your settings.json is not touched.".to_string(),
        theme::secondary(),
    );
    // `~` rather than the absolute home, which is the half that pushes the
    // interesting end of the path off the dialog.
    let home = crate::util::home_dir();
    let dir = claude_plugin::plugin_dir();
    let shown = match dir.strip_prefix(&home) {
        Ok(rest) => format!("~/{}", rest.display()),
        Err(_) => dir.display().to_string(),
    };
    column.text(frame, format!("  {shown}/"), theme::muted());
    for name in &names {
        column.text(frame, format!("    {name}"), theme::muted());
    }
    if !claude_plugin::jq_available() {
        column.gap();
        column.text(
            frame,
            "jq is not on PATH. The hook reads the session's own name with it,".to_string(),
            theme::destructive(),
        );
        column.text(
            frame,
            "so until jq is installed this does nothing at all.".to_string(),
            theme::destructive(),
        );
    }
    column.gap();

    let controls: Vec<_> = modal
        .actions()
        .iter()
        .enumerate()
        .map(|(index, action)| {
            let variant = if action.is_destructive() {
                theme::Variant::Destructive
            } else {
                theme::Variant::Normal
            };
            control(action.label(), modal.focus == index, variant, index)
        })
        .collect();
    column.controls(frame, hits, controls, true);
}
