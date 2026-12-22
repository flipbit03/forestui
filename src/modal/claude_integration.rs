//! The dialog that installs and removes the Claude Code integration.

use crate::modal::{IntegrationAction, ModalEffect, ModalOutcome};
use ratatui::crossterm::event::{KeyCode, KeyEvent};

/// Install and remove the Claude Code integration.
///
/// Everything it can do is derived from what is on disk right now, so the
/// dialog cannot offer an upgrade that is not available or an uninstall of
/// something that was never installed. The action list is built once and both
/// the key handler and the renderer walk it, so what is drawn is what fires.
#[derive(Debug, Clone)]
pub struct ClaudeIntegrationModal {
    pub status: crate::services::claude_plugin::Status,
    /// What the last action did, shown under the status.
    pub message: Option<String>,
    /// Index into [`Self::actions`].
    pub focus: usize,
}

impl Default for ClaudeIntegrationModal {
    fn default() -> Self {
        Self::new()
    }
}

impl ClaudeIntegrationModal {
    pub fn new() -> Self {
        Self {
            status: crate::services::claude_plugin::status(),
            message: None,
            focus: 0,
        }
    }

    pub fn actions(&self) -> Vec<IntegrationAction> {
        use crate::services::claude_plugin::Status;
        let mut actions = vec![match self.status {
            Status::NotInstalled => IntegrationAction::Install,
            Status::Installed => IntegrationAction::Reinstall,
            Status::Outdated { .. } => IntegrationAction::Upgrade,
            Status::Drifted(_) | Status::Newer { .. } => IntegrationAction::Overwrite,
        }];
        if !matches!(self.status, Status::NotInstalled) {
            actions.push(IntegrationAction::Uninstall);
        }
        actions.push(IntegrationAction::Close);
        actions
    }

    /// Re-read the status after an action, and keep the focus in range: the
    /// action list shrinks by one the moment the plugin is uninstalled.
    pub fn refresh(&mut self, message: impl Into<String>) {
        self.status = crate::services::claude_plugin::status();
        self.message = Some(message.into());
        self.focus = self.focus.min(self.actions().len().saturating_sub(1));
    }

    pub fn set_focus(&mut self, index: usize) {
        if index < self.actions().len() {
            self.focus = index;
        }
    }

    pub fn handle_key(&mut self, key: KeyEvent) -> ModalOutcome {
        let count = self.actions().len();
        match key.code {
            KeyCode::Esc => ModalOutcome::Close,
            KeyCode::Left | KeyCode::Up | KeyCode::BackTab => {
                self.focus = (self.focus + count - 1) % count;
                ModalOutcome::None
            }
            KeyCode::Right | KeyCode::Down | KeyCode::Tab => {
                self.focus = (self.focus + 1) % count;
                ModalOutcome::None
            }
            KeyCode::Enter => match self.actions()[self.focus] {
                IntegrationAction::Close => ModalOutcome::Close,
                action => ModalOutcome::Effect(ModalEffect::ClaudePlugin(action)),
            },
            _ => ModalOutcome::None,
        }
    }
}
