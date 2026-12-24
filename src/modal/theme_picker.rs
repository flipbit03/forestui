//! The theme picker, opened from Settings.

use super::{is_escape, wrap_dec};
use crate::modal::{ModalOutcome, ModalResult};
use ratatui::crossterm::event::{KeyCode, KeyEvent};

/// Scrollable list over [`crate::theme::THEMES`]. Moving the highlight applies
/// the candidate theme to the whole app immediately — the panes behind the
/// dialog are the preview — and Esc puts back what was active when the picker
/// opened. Enter commits the slug to the Settings dialog underneath, which
/// still has to be saved to persist it.
#[derive(Debug)]
pub struct ThemePickerModal {
    /// Highlighted row, an index into [`crate::theme::THEMES`].
    pub index: usize,
    /// The theme Esc goes back to: the one active when the picker opened, or
    /// the one another forestui has saved since.
    pub(super) opened_with: &'static str,
}

impl ThemePickerModal {
    pub fn new() -> Self {
        let opened_with = crate::theme::active().slug;
        Self {
            index: crate::theme::THEMES
                .iter()
                .position(|t| t.slug == opened_with)
                .unwrap_or(0),
            opened_with,
        }
    }

    /// Move the highlight and apply the candidate, clamped to the list.
    pub fn select(&mut self, index: usize) {
        self.index = index.min(crate::theme::THEMES.len() - 1);
        crate::theme::set_active(crate::theme::THEMES[self.index].slug);
    }

    /// One step in either direction, for the wheel: unlike the arrow keys it
    /// does not wrap, so scrolling to an end stops there the way every
    /// scrolled list does.
    pub fn step(&mut self, delta: isize) {
        let stepped = self.index.saturating_add_signed(delta);
        self.select(stepped);
    }

    pub(super) fn handle_key(&mut self, key: KeyEvent) -> ModalOutcome {
        if is_escape(key) {
            crate::theme::set_active(self.opened_with);
            return ModalOutcome::Close;
        }
        let len = crate::theme::THEMES.len();
        match key.code {
            KeyCode::Up | KeyCode::BackTab => {
                self.select(wrap_dec(self.index, len));
                ModalOutcome::None
            }
            KeyCode::Down | KeyCode::Tab => {
                self.select((self.index + 1) % len);
                ModalOutcome::None
            }
            KeyCode::Home => {
                self.select(0);
                ModalOutcome::None
            }
            KeyCode::End => {
                self.select(len - 1);
                ModalOutcome::None
            }
            KeyCode::Enter => ModalOutcome::Submit(ModalResult::ThemeChosen(
                crate::theme::THEMES[self.index].slug,
            )),
            _ => ModalOutcome::None,
        }
    }
}

impl Default for ThemePickerModal {
    fn default() -> Self {
        Self::new()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::modal::SettingsModal;
    use crate::modal::test_support::key;
    use crate::models::Settings;

    /// The picker's contract: moving the highlight applies the candidate to
    /// the whole app, Esc restores what was active when it opened, and Enter
    /// commits the slug while leaving the preview in place.
    #[test]
    fn theme_picker_previews_commits_and_reverts() {
        let _guard = crate::theme::test_lock();
        crate::theme::set_active("forest-dark");

        let mut picker = ThemePickerModal::new();
        picker.handle_key(key(KeyCode::Down));
        assert_eq!(crate::theme::active().slug, crate::theme::THEMES[1].slug);
        assert!(matches!(
            picker.handle_key(key(KeyCode::Esc)),
            ModalOutcome::Close
        ));
        assert_eq!(crate::theme::active().slug, "forest-dark");

        let mut picker = ThemePickerModal::new();
        picker.handle_key(key(KeyCode::Down));
        let ModalOutcome::Submit(ModalResult::ThemeChosen(slug)) =
            picker.handle_key(key(KeyCode::Enter))
        else {
            panic!("Enter must commit the highlighted theme");
        };
        assert_eq!(slug, crate::theme::THEMES[1].slug);
        assert_eq!(crate::theme::active().slug, slug);
        // The guard restores the pre-test theme on drop.
    }

    /// An unknown stored slug resolves to the default when the dialog opens,
    /// so a hand-edited or future-versioned file neither crashes nor persists
    /// an unknown value forward.
    #[test]
    fn unknown_theme_names_resolve_to_the_default_slug() {
        let settings = Settings {
            theme_name: "some-future-theme".into(),
            ..Settings::default()
        };
        let modal = SettingsModal::new(&settings);
        assert_eq!(modal.theme_slug, "forest-dark");
    }
}
