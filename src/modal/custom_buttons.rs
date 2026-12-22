//! The list of custom Claude buttons, opened from Settings.

use super::is_escape;
use crate::modal::{EditButtonModal, Modal, ModalOutcome, ModalResult};
use crate::models::CustomClaudeButton;
use ratatui::crossterm::event::{KeyCode, KeyEvent};

#[derive(Debug)]
pub struct CustomButtonsModal {
    pub buttons: Vec<CustomClaudeButton>,
    pub selected: usize,
    /// Index being edited, so the child's result lands in the right slot.
    pub editing: Option<usize>,
}

impl CustomButtonsModal {
    pub fn new(buttons: Vec<CustomClaudeButton>) -> Self {
        Self {
            buttons,
            selected: 0,
            editing: None,
        }
    }

    pub(super) fn apply_edit(&mut self, button: CustomClaudeButton) {
        match self.editing.take() {
            Some(index) if index < self.buttons.len() => self.buttons[index] = button,
            _ => self.buttons.push(button),
        }
    }

    /// The saved buttons changed from `was` to `now` under this list. It follows
    /// unless it has been edited, or one of its buttons is being.
    pub(super) fn buttons_changed(
        &mut self,
        was: &[CustomClaudeButton],
        now: &[CustomClaudeButton],
    ) {
        if self.buttons == was && self.editing.is_none() {
            self.buttons = now.to_vec();
            self.selected = self.selected.min(now.len().saturating_sub(1));
        }
    }

    fn swap(&mut self, index: usize, delta: isize) {
        let target = index as isize + delta;
        if target < 0 || target as usize >= self.buttons.len() {
            return;
        }
        let target = target as usize;
        self.buttons.swap(index, target);
        self.selected = target;
    }

    pub(super) fn handle_key(&mut self, key: KeyEvent) -> ModalOutcome {
        if is_escape(key) {
            return ModalOutcome::Close;
        }
        let len = self.buttons.len();
        match key.code {
            KeyCode::Up => {
                self.selected = self.selected.saturating_sub(1);
            }
            KeyCode::Down if len > 0 => {
                self.selected = (self.selected + 1).min(len - 1);
            }
            KeyCode::Char('a') => {
                self.editing = None;
                return ModalOutcome::Push(Box::new(Modal::EditButton(Box::new(
                    EditButtonModal::new(None, &self.buttons, None),
                ))));
            }
            KeyCode::Enter | KeyCode::Char('e') if self.selected < len => {
                self.editing = Some(self.selected);
                return ModalOutcome::Push(Box::new(Modal::EditButton(Box::new(
                    EditButtonModal::new(
                        Some(self.buttons[self.selected].clone()),
                        &self.buttons,
                        Some(self.selected),
                    ),
                ))));
            }
            KeyCode::Char('d') | KeyCode::Delete if self.selected < len => {
                self.buttons.remove(self.selected);
                self.selected = self.selected.min(self.buttons.len().saturating_sub(1));
            }
            KeyCode::Char('K') => self.swap(self.selected, -1),
            KeyCode::Char('J') => self.swap(self.selected, 1),
            KeyCode::Char('s') => {
                return ModalOutcome::Submit(ModalResult::CustomButtonsSaved(self.buttons.clone()));
            }
            _ => {}
        }
        ModalOutcome::None
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::modal::test_support::key;

    #[test]
    fn custom_buttons_reorder_and_delete() {
        let make = |name: &str| CustomClaudeButton {
            label: name.into(),
            prefix: name.to_lowercase(),
            command: "claude".into(),
        };
        let mut modal = CustomButtonsModal::new(vec![make("A"), make("B"), make("C")]);
        modal.selected = 2;
        modal.handle_key(key(KeyCode::Char('K')));
        assert_eq!(modal.buttons[1].label, "C");
        assert_eq!(modal.selected, 1);

        modal.handle_key(key(KeyCode::Char('d')));
        assert_eq!(modal.buttons.len(), 2);
        assert!(matches!(
            modal.handle_key(key(KeyCode::Char('s'))),
            ModalOutcome::Submit(ModalResult::CustomButtonsSaved(_))
        ));
    }
}
