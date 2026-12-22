//! The spinner style and speed pickers, opened from Settings.

use super::{is_escape, wrap_dec};
use crate::modal::{ModalOutcome, ModalResult};
use ratatui::crossterm::event::{KeyCode, KeyEvent};

/// What an [`AgentPickerModal`] chooses.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AgentPickerKind {
    /// Every spinner style, each animating at the current speed.
    Style,
    /// Every speed, each animating the current style.
    Speed,
}

/// A list of spinner styles or speeds where every row animates, so the
/// choice is made by watching rather than imagining. Enter commits to the
/// Settings dialog underneath, which still has to be saved.
#[derive(Debug)]
pub struct AgentPickerModal {
    pub kind: AgentPickerKind,
    /// Highlighted row.
    pub index: usize,
    /// The style and speed the dialog opened with: the row animations use
    /// whichever of the two this picker is not choosing.
    pub spinner: &'static str,
    pub speed_ms: u64,
}

impl AgentPickerModal {
    pub fn styles(spinner: &'static str, speed_ms: u64) -> Self {
        let index = crate::agent_status::SPINNERS
            .iter()
            .position(|s| s.slug == spinner)
            .unwrap_or(0);
        Self {
            kind: AgentPickerKind::Style,
            index,
            spinner,
            speed_ms,
        }
    }

    pub fn speeds(spinner: &'static str, speed_ms: u64) -> Self {
        let index = crate::agent_status::SPEEDS_MS
            .iter()
            .position(|ms| *ms == speed_ms)
            .unwrap_or(0);
        Self {
            kind: AgentPickerKind::Speed,
            index,
            spinner,
            speed_ms,
        }
    }

    pub fn len(&self) -> usize {
        match self.kind {
            AgentPickerKind::Style => crate::agent_status::SPINNERS.len(),
            AgentPickerKind::Speed => crate::agent_status::SPEEDS_MS.len(),
        }
    }

    pub fn select(&mut self, index: usize) {
        self.index = index.min(self.len() - 1);
    }

    pub(super) fn handle_key(&mut self, key: KeyEvent) -> ModalOutcome {
        if is_escape(key) {
            return ModalOutcome::Close;
        }
        let len = self.len();
        match key.code {
            KeyCode::Up | KeyCode::BackTab => self.index = wrap_dec(self.index, len),
            KeyCode::Down | KeyCode::Tab => self.index = (self.index + 1) % len,
            KeyCode::Home => self.index = 0,
            KeyCode::End => self.index = len - 1,
            KeyCode::Enter => {
                return ModalOutcome::Submit(match self.kind {
                    AgentPickerKind::Style => {
                        ModalResult::SpinnerChosen(crate::agent_status::SPINNERS[self.index].slug)
                    }
                    AgentPickerKind::Speed => {
                        ModalResult::SpinnerSpeedChosen(crate::agent_status::SPEEDS_MS[self.index])
                    }
                });
            }
            _ => {}
        }
        ModalOutcome::None
    }
}
