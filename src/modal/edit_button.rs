//! Adding or editing one custom Claude button.

use super::{cycle_focus, edit_input, is_escape};
use crate::modal::{ModalOutcome, ModalResult};
use crate::models::{
    CustomClaudeButton, MAX_BUTTON_LABEL_LENGTH, MAX_BUTTON_PREFIX_LENGTH,
    MAX_CLAUDE_COMMAND_LENGTH, derive_prefix, validate_button_label, validate_button_prefix,
    validate_claude_command,
};
use crate::ui::widgets::TextInput;
use ratatui::crossterm::event::{KeyCode, KeyEvent};

#[derive(Debug)]
pub struct EditButtonModal {
    pub label: TextInput,
    pub prefix: TextInput,
    pub command: TextInput,
    pub is_edit: bool,
    pub other_labels: Vec<String>,
    pub other_prefixes: Vec<String>,
    /// Whether the prefix still auto-follows the label.
    pub follows: bool,
    pub error: String,
    /// One of the `FOCUS_*` constants; see [`EditButtonModal`].
    pub focus: usize,
}

impl EditButtonModal {
    /// The focus ring, in the order `ui/modals/edit_button.rs` draws it.
    pub const FOCUS_LABEL: usize = 0;
    pub const FOCUS_PREFIX: usize = 1;
    pub const FOCUS_COMMAND: usize = 2;
    pub const FOCUS_SAVE: usize = 3;
    pub const FOCUS_CANCEL: usize = 4;
    pub const FIELDS: usize = Self::FOCUS_CANCEL + 1;

    pub fn new(
        existing: Option<CustomClaudeButton>,
        all: &[CustomClaudeButton],
        editing_index: Option<usize>,
    ) -> Self {
        let others: Vec<&CustomClaudeButton> = all
            .iter()
            .enumerate()
            .filter(|(i, _)| Some(*i) != editing_index)
            .map(|(_, b)| b)
            .collect();

        let follows = existing
            .as_ref()
            .map(|b| b.prefix == derive_prefix(&b.label))
            .unwrap_or(true);

        Self {
            label: TextInput::new(
                existing
                    .as_ref()
                    .map(|b| b.label.clone())
                    .unwrap_or_default(),
            )
            .with_placeholder("e.g., YoloDisc")
            .with_max_length(MAX_BUTTON_LABEL_LENGTH),
            prefix: TextInput::new(
                existing
                    .as_ref()
                    .map(|b| b.prefix.clone())
                    .unwrap_or_default(),
            )
            .with_placeholder("e.g., yolodisc")
            .with_max_length(MAX_BUTTON_PREFIX_LENGTH),
            command: TextInput::new(
                existing
                    .as_ref()
                    .map(|b| b.command.clone())
                    .unwrap_or_default(),
            )
            .with_placeholder("e.g., claude --dangerously-skip-permissions")
            .with_max_length(MAX_CLAUDE_COMMAND_LENGTH),
            is_edit: existing.is_some(),
            other_labels: others.iter().map(|b| b.label.clone()).collect(),
            other_prefixes: others.iter().map(|b| b.prefix.clone()).collect(),
            follows,
            error: String::new(),
            focus: Self::FOCUS_LABEL,
        }
    }

    pub fn title(&self) -> &'static str {
        if self.is_edit {
            "Edit Button"
        } else {
            "Add Button"
        }
    }

    fn save(&mut self) -> ModalOutcome {
        let label = self.label.value().trim().to_string();
        let prefix = self.prefix.value().trim().to_string();
        let command = self.command.value().trim().to_string();

        let command_error = if command.is_empty() {
            Some("Command cannot be empty".to_string())
        } else {
            validate_claude_command(&command)
        };

        // Report the first failing rule, in the order the fields are shown.
        let first_error = [
            validate_button_label(&label),
            validate_button_prefix(&prefix),
            command_error,
        ]
        .into_iter()
        .flatten()
        .next();
        if let Some(error) = first_error {
            self.error = error;
            return ModalOutcome::None;
        }

        if self.other_labels.contains(&label) {
            self.error = "Another button already uses this label".into();
            return ModalOutcome::None;
        }
        if self.other_prefixes.contains(&prefix) {
            self.error = "Another button already uses this tag".into();
            return ModalOutcome::None;
        }

        self.error.clear();
        ModalOutcome::Submit(ModalResult::CustomButtonSaved(Box::new(
            CustomClaudeButton {
                label,
                prefix,
                command,
            },
        )))
    }

    pub(super) fn handle_key(&mut self, key: KeyEvent) -> ModalOutcome {
        if is_escape(key) {
            return ModalOutcome::Close;
        }

        match self.focus {
            Self::FOCUS_LABEL if edit_input(&mut self.label, key) => {
                if self.follows {
                    self.prefix.set_value(derive_prefix(self.label.value()));
                }
                return ModalOutcome::None;
            }
            Self::FOCUS_PREFIX if edit_input(&mut self.prefix, key) => {
                self.follows = self.prefix.value() == derive_prefix(self.label.value());
                return ModalOutcome::None;
            }
            Self::FOCUS_COMMAND if edit_input(&mut self.command, key) => return ModalOutcome::None,
            _ => {}
        }

        if cycle_focus(&mut self.focus, Self::FIELDS, key) {
            return ModalOutcome::None;
        }

        match (self.focus, key.code) {
            (Self::FOCUS_CANCEL, KeyCode::Enter) => ModalOutcome::Close,
            (_, KeyCode::Enter) => self.save(),
            _ => ModalOutcome::None,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::modal::test_support::{key, typed};

    #[test]
    fn edit_button_prefix_follows_label_until_edited() {
        let mut modal = EditButtonModal::new(None, &[], None);
        for k in typed("Yolo Disc") {
            modal.handle_key(k);
        }
        assert_eq!(modal.prefix.value(), "yolo-disc");

        modal.focus = EditButtonModal::FOCUS_PREFIX;
        modal.handle_key(key(KeyCode::Backspace));
        assert!(!modal.follows);

        modal.focus = EditButtonModal::FOCUS_LABEL;
        modal.handle_key(key(KeyCode::Char('X')));
        assert_eq!(modal.prefix.value(), "yolo-dis");
    }

    #[test]
    fn edit_button_rejects_duplicates_and_empty_command() {
        let existing = vec![CustomClaudeButton {
            label: "Opus".into(),
            prefix: "opus".into(),
            command: "claude --model opus".into(),
        }];
        let mut modal = EditButtonModal::new(None, &existing, None);
        modal.label.set_value("Opus");
        modal.prefix.set_value("other");
        modal.focus = EditButtonModal::FOCUS_SAVE;
        modal.handle_key(key(KeyCode::Enter));
        assert_eq!(modal.error, "Command cannot be empty");

        modal.command.set_value("claude");
        modal.handle_key(key(KeyCode::Enter));
        assert!(modal.error.contains("label"));

        modal.label.set_value("Fresh");
        assert!(matches!(
            modal.handle_key(key(KeyCode::Enter)),
            ModalOutcome::Submit(ModalResult::CustomButtonSaved(_))
        ));
    }
}
