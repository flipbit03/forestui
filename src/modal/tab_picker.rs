//! The tab separator and colour pickers, opened from Settings.

use super::{edit_input, is_escape, wrap_dec};
use crate::modal::{ModalOutcome, ModalResult, SettingsModal};
use crate::ui::widgets::TextInput;
use ratatui::crossterm::event::{KeyCode, KeyEvent};

/// What a [`TabPickerModal`] chooses.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TabPickerKind {
    Separator,
    Colour,
}

impl TabPickerKind {
    /// The presets, `(label, value)`.
    pub fn presets(self) -> &'static [(&'static str, &'static str)] {
        match self {
            Self::Separator => crate::services::tmux_status::SEPARATORS,
            Self::Colour => crate::services::tmux_status::SEPARATOR_COLOURS,
        }
    }

    /// Why `value` cannot be chosen, or `None`.
    pub fn error(self, value: &str) -> Option<&'static str> {
        match self {
            Self::Separator => crate::services::tmux_status::separator_error(value),
            Self::Colour => crate::services::tmux_status::colour_error(value),
        }
    }
}

/// A list of separator or colour presets, each drawn as it would look, and a
/// last `custom…` row with a one-line input for anything else. Enter commits
/// to the Settings dialog underneath, which still has to be saved; invalid
/// custom input is refused here, with the reason under the input.
#[derive(Debug)]
pub struct TabPickerModal {
    pub kind: TabPickerKind,
    /// Highlighted row: a preset, or [`TabPickerModal::custom_row`].
    pub index: usize,
    pub custom: TextInput,
    pub error: String,
    /// The dialog's separator and colour, so each row is drawn in context:
    /// separators in the chosen colour, colours on the chosen separator.
    pub separator: String,
    pub colour: String,
}

impl TabPickerModal {
    pub fn new(kind: TabPickerKind, settings: &SettingsModal) -> Self {
        let current = match kind {
            TabPickerKind::Separator => &settings.tab_separator,
            TabPickerKind::Colour => &settings.tab_separator_colour,
        };
        let presets = kind.presets();
        let preset = presets.iter().position(|(_, value)| value == current);
        let placeholder = match kind {
            TabPickerKind::Separator => "one character",
            TabPickerKind::Colour => "colour0–colour255 or #rrggbb",
        };
        Self {
            kind,
            index: preset.unwrap_or(presets.len()),
            custom: TextInput::new(if preset.is_some() {
                String::new()
            } else {
                current.clone()
            })
            .with_placeholder(placeholder),
            error: String::new(),
            separator: settings.tab_separator.clone(),
            colour: settings.tab_separator_colour.clone(),
        }
    }

    /// The `custom…` row's index, after every preset.
    pub fn custom_row(&self) -> usize {
        self.kind.presets().len()
    }

    pub fn len(&self) -> usize {
        self.custom_row() + 1
    }

    pub fn select(&mut self, index: usize) {
        self.index = index.min(self.len() - 1);
    }

    fn submit(&mut self) -> ModalOutcome {
        let value = match self.kind.presets().get(self.index) {
            Some((_, value)) => value.to_string(),
            None => self.custom.value().to_string(),
        };
        if let Some(error) = self.kind.error(&value) {
            self.error = error.to_string();
            return ModalOutcome::None;
        }
        ModalOutcome::Submit(match self.kind {
            TabPickerKind::Separator => ModalResult::TabSeparatorChosen(value),
            TabPickerKind::Colour => ModalResult::TabColourChosen(value),
        })
    }

    pub(super) fn handle_key(&mut self, key: KeyEvent) -> ModalOutcome {
        if is_escape(key) {
            return ModalOutcome::Close;
        }
        // On the custom row the input takes every editing key; the arrows
        // up and down still leave it.
        if self.index == self.custom_row() && edit_input(&mut self.custom, key) {
            self.error.clear();
            return ModalOutcome::None;
        }
        let len = self.len();
        match key.code {
            KeyCode::Up | KeyCode::BackTab => self.index = wrap_dec(self.index, len),
            KeyCode::Down | KeyCode::Tab => self.index = (self.index + 1) % len,
            KeyCode::Home => self.index = 0,
            KeyCode::End => self.index = len - 1,
            KeyCode::Enter => return self.submit(),
            _ => {}
        }
        ModalOutcome::None
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::modal::Modal;
    use crate::modal::test_support::{key, saved, typed};
    use crate::models::Settings;

    /// A picker's choice goes back into the dialog, and only Save carries
    /// it out; Cancel and Esc carry nothing.
    #[test]
    fn tab_pickers_return_to_the_dialog() {
        let mut settings = Modal::Settings(Box::new(SettingsModal::new(&Settings::default())));
        let Modal::Settings(dialog) = &settings else {
            unreachable!()
        };
        let mut picker = TabPickerModal::new(TabPickerKind::Separator, dialog);
        picker.handle_key(key(KeyCode::Down));
        picker.handle_key(key(KeyCode::Down));
        let ModalOutcome::Submit(result) = picker.handle_key(key(KeyCode::Enter)) else {
            panic!("heavy bar is a preset")
        };
        settings.receive_child(&result);

        let Modal::Settings(dialog) = &settings else {
            unreachable!()
        };
        let mut picker = TabPickerModal::new(TabPickerKind::Colour, dialog);
        assert_eq!(picker.index, 4, "opens on blue");
        picker.handle_key(key(KeyCode::End));
        for event in typed("#ff8800") {
            picker.handle_key(event);
        }
        let ModalOutcome::Submit(result) = picker.handle_key(key(KeyCode::Enter)) else {
            panic!("a valid custom colour")
        };
        settings.receive_child(&result);

        let Modal::Settings(dialog) = &mut settings else {
            unreachable!()
        };
        assert_eq!(dialog.tab_separator, "┃");
        assert_eq!(dialog.tab_separator_colour, "#ff8800");
        // A colour the picker does not offer opens on the custom row with
        // the value in the input.
        let reopened = TabPickerModal::new(TabPickerKind::Colour, dialog);
        assert_eq!(reopened.index, reopened.custom_row());
        assert_eq!(reopened.custom.value(), "#ff8800");

        dialog.focus = SettingsModal::FOCUS_CANCEL;
        assert!(matches!(
            dialog.handle_key(key(KeyCode::Enter)),
            ModalOutcome::Close
        ));
        dialog.focus = SettingsModal::FOCUS_SAVE;
        let saved = saved(dialog.handle_key(key(KeyCode::Enter)));
        assert_eq!(saved.tab_separator, "┃");
        assert_eq!(saved.tab_separator_colour, "#ff8800");
    }

    /// Custom input that tmux could not take is refused in the picker, with
    /// the reason, and typing again clears it.
    #[test]
    fn tab_pickers_refuse_invalid_custom_input() {
        let dialog = SettingsModal::new(&Settings::default());
        let mut picker = TabPickerModal::new(TabPickerKind::Separator, &dialog);
        picker.select(picker.custom_row());
        for (input, message) in [
            ("ab", "must be one character"),
            ("#", "# is not allowed"),
            ("界", "must be 1 column wide"),
        ] {
            picker.custom.set_value(input);
            assert!(matches!(
                picker.handle_key(key(KeyCode::Enter)),
                ModalOutcome::None
            ));
            assert_eq!(picker.error, message, "{input}");
        }
        picker.handle_key(key(KeyCode::Backspace));
        assert!(picker.error.is_empty());

        let mut picker = TabPickerModal::new(TabPickerKind::Colour, &dialog);
        picker.select(picker.custom_row());
        picker.custom.set_value("red");
        picker.handle_key(key(KeyCode::Enter));
        assert_eq!(picker.error, "colour0–colour255 or #rrggbb");
        // Esc leaves without a value.
        assert!(matches!(
            picker.handle_key(key(KeyCode::Esc)),
            ModalOutcome::Close
        ));
    }
}
