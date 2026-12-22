//! The yes/no confirmation.

use super::is_escape;
use crate::modal::{ConfirmAction, ModalOutcome, ModalResult};
use ratatui::crossterm::event::{KeyCode, KeyEvent};

#[derive(Debug)]
pub struct ConfirmModal {
    pub title: String,
    pub message: String,
    pub action: ConfirmAction,
    /// `true` when the destructive choice is highlighted.
    pub confirm_focused: bool,
    /// Submit keys are ignored until this instant. Set on confirms pushed by a
    /// *background event*: a keystroke queued before the modal appeared (a `y`
    /// aimed at ClaudeYolo, letters typed into the modal underneath) must not
    /// confirm a dialog the user never saw. Cancel always works.
    armed_at: Option<std::time::Instant>,
}

/// Long enough to outlive any keystroke already in the event queue, far too
/// short for a human deliberately confirming to notice.
const CONFIRM_ARM_DELAY: std::time::Duration = std::time::Duration::from_millis(400);

impl ConfirmModal {
    pub fn new(
        title: impl Into<String>,
        message: impl Into<String>,
        action: ConfirmAction,
    ) -> Self {
        Self {
            title: title.into(),
            message: message.into(),
            action,
            confirm_focused: false,
            armed_at: None,
        }
    }

    /// For confirms pushed by a background event rather than a user action.
    pub fn with_arm_delay(mut self) -> Self {
        self.armed_at = Some(std::time::Instant::now() + CONFIRM_ARM_DELAY);
        self
    }

    #[cfg(test)]
    pub fn disarm(&mut self) {
        self.armed_at = None;
    }

    fn submit_armed(&self) -> bool {
        self.armed_at
            .is_none_or(|at| std::time::Instant::now() >= at)
    }

    pub(super) fn handle_key(&mut self, key: KeyEvent) -> ModalOutcome {
        if is_escape(key) {
            return ModalOutcome::Close;
        }
        match key.code {
            KeyCode::Left | KeyCode::Right | KeyCode::Tab | KeyCode::BackTab => {
                self.confirm_focused = !self.confirm_focused;
                ModalOutcome::None
            }
            KeyCode::Char('y') | KeyCode::Char('Y') => {
                if self.submit_armed() {
                    ModalOutcome::Submit(ModalResult::Confirmed(self.action.clone()))
                } else {
                    ModalOutcome::None
                }
            }
            KeyCode::Char('n') | KeyCode::Char('N') => ModalOutcome::Close,
            KeyCode::Enter => {
                if self.confirm_focused && self.submit_armed() {
                    ModalOutcome::Submit(ModalResult::Confirmed(self.action.clone()))
                } else if !self.confirm_focused {
                    ModalOutcome::Close
                } else {
                    ModalOutcome::None
                }
            }
            _ => ModalOutcome::None,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::modal::test_support::key;
    use uuid::Uuid;

    /// "Switch" is the safe choice and must not wear the destructive colour.
    #[test]
    fn only_destructive_confirms_read_as_destructive() {
        assert!(ConfirmAction::DeleteWorktree(Uuid::new_v4()).is_destructive());
        assert!(
            ConfirmAction::DeleteClaudeSession {
                path: "/x".into(),
                session_id: "s".into(),
                title: "t".into(),
            }
            .is_destructive()
        );
        let switch = ConfirmAction::SwitchToWindow {
            window_id: "@1".into(),
            window_name: "claude:wt".into(),
        };
        assert!(!switch.is_destructive());
        assert_eq!(switch.confirm_label(), "Switch");
    }

    #[test]
    fn confirm_needs_an_explicit_yes() {
        let mut modal = ConfirmModal::new(
            "Delete",
            "sure?",
            ConfirmAction::DeleteWorktree(Uuid::new_v4()),
        );
        // Enter defaults to Cancel.
        assert!(matches!(
            modal.handle_key(key(KeyCode::Enter)),
            ModalOutcome::Close
        ));
        assert!(matches!(
            modal.handle_key(key(KeyCode::Char('y'))),
            ModalOutcome::Submit(ModalResult::Confirmed(_))
        ));
    }
}
