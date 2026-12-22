//! A one-line text field and the keys it owns, apart from how it is drawn
//! (`ui::widgets::text_input`): the dialogs hold their fields as state.

use ratatui::crossterm::event::{KeyCode, KeyEvent, KeyModifiers};

/// Whether a key press is the bare character, and so may fire a letter
/// shortcut.
///
/// `Ctrl` and `Alt` combinations belong to the terminal and to tmux; forestui
/// binding them by accident is how `Ctrl+A` opened Add Repository and `Ctrl+D`
/// deleted a worktree, because every shortcut in the app matches on
/// `KeyCode::Char` alone (Defect B of issue #51). A prefix of `C-a` with
/// `bind C-a send-prefix` puts a literal `Ctrl+A` into the pane by design, so
/// the app *will* be handed these keys and must decline them. `Shift` is
/// allowed — `A` (Archived) is a binding.
pub fn is_plain_press(key: KeyEvent) -> bool {
    key.modifiers.difference(KeyModifiers::SHIFT).is_empty()
}

/// Whether a modifier-carrying key is one [`TextInput`] itself acts on.
///
/// The exception list for the rule above: a focused field has to keep its
/// `Ctrl+U`, so the shortcut guards ask here before dropping a modified key.
/// Both sides read this one function, so adding an editing combination cannot
/// leave it filtered out before the field ever sees it.
pub fn text_input_claims(key: KeyEvent) -> bool {
    key.code == KeyCode::Char('u') && key.modifiers.contains(KeyModifiers::CONTROL)
}

/// A single-line text field with a cursor.
///
/// Hand-rolled rather than pulled from a crate: the app needs exactly insert,
/// delete, and horizontal cursor movement, and owning it keeps the widget's
/// behaviour identical across every modal.
#[derive(Debug, Clone, Default)]
pub struct TextInput {
    value: String,
    /// Cursor position as a character index.
    cursor: usize,
    pub placeholder: String,
    pub max_length: Option<usize>,
}

impl TextInput {
    pub fn new(value: impl Into<String>) -> Self {
        let value = value.into();
        let cursor = value.chars().count();
        Self {
            value,
            cursor,
            placeholder: String::new(),
            max_length: None,
        }
    }

    pub fn with_placeholder(mut self, placeholder: impl Into<String>) -> Self {
        self.placeholder = placeholder.into();
        self
    }

    pub fn with_max_length(mut self, max: usize) -> Self {
        self.max_length = Some(max);
        self
    }

    pub fn value(&self) -> &str {
        &self.value
    }

    pub fn cursor(&self) -> usize {
        self.cursor
    }

    pub fn is_empty(&self) -> bool {
        self.value.is_empty()
    }

    pub fn set_value(&mut self, value: impl Into<String>) {
        self.value = value.into();
        self.cursor = self.value.chars().count();
    }

    fn byte_index(&self, char_index: usize) -> usize {
        self.value
            .char_indices()
            .nth(char_index)
            .map(|(i, _)| i)
            .unwrap_or(self.value.len())
    }

    pub fn insert(&mut self, ch: char) {
        if let Some(max) = self.max_length
            && self.value.chars().count() >= max
        {
            return;
        }
        let at = self.byte_index(self.cursor);
        self.value.insert(at, ch);
        self.cursor += 1;
    }

    pub fn backspace(&mut self) {
        if self.cursor == 0 {
            return;
        }
        let at = self.byte_index(self.cursor - 1);
        self.value.remove(at);
        self.cursor -= 1;
    }

    pub fn delete(&mut self) {
        if self.cursor >= self.value.chars().count() {
            return;
        }
        let at = self.byte_index(self.cursor);
        self.value.remove(at);
    }

    pub fn move_left(&mut self) {
        self.cursor = self.cursor.saturating_sub(1);
    }

    pub fn move_right(&mut self) {
        self.cursor = (self.cursor + 1).min(self.value.chars().count());
    }

    pub fn move_home(&mut self) {
        self.cursor = 0;
    }

    pub fn move_end(&mut self) {
        self.cursor = self.value.chars().count();
    }

    /// Apply a text-editing key. Returns whether the key was consumed.
    ///
    /// The one implementation for every text field in the app — the modals and
    /// the detail pane's rename fields both route here, so an editing
    /// improvement (word delete, paste, a cursor fix) cannot land in one and
    /// silently miss the other. Callers layer their own Enter/Escape handling.
    pub fn apply_edit_key(&mut self, key: KeyEvent) -> bool {
        match key.code {
            // A modified character is either an editing combination or not
            // ours at all — inserting it would have typed the letter out of
            // `Alt+d` into the field.
            //
            // Not collapsible into the guard: an unclaimed combination must
            // stop here and answer `false`, not fall through to the insert.
            KeyCode::Char(_) if !is_plain_press(key) => {
                let claimed = text_input_claims(key);
                if claimed {
                    self.kill_to_start();
                }
                claimed
            }
            KeyCode::Char(c) => {
                self.insert(c);
                true
            }
            KeyCode::Backspace => {
                self.backspace();
                true
            }
            KeyCode::Delete => {
                self.delete();
                true
            }
            KeyCode::Left => {
                self.move_left();
                true
            }
            KeyCode::Right => {
                self.move_right();
                true
            }
            KeyCode::Home => {
                self.move_home();
                true
            }
            KeyCode::End => {
                self.move_end();
                true
            }
            _ => false,
        }
    }

    /// Delete every character before the cursor (readline's `Ctrl+U`).
    pub fn kill_to_start(&mut self) {
        let at = self.byte_index(self.cursor);
        self.value.drain(..at);
        self.cursor = 0;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn editing_moves_the_cursor() {
        let mut input = TextInput::new("");
        for ch in "abc".chars() {
            input.insert(ch);
        }
        assert_eq!(input.value(), "abc");
        assert_eq!(input.cursor(), 3);

        input.move_left();
        input.insert('X');
        assert_eq!(input.value(), "abXc");

        input.backspace();
        assert_eq!(input.value(), "abc");

        input.move_home();
        input.delete();
        assert_eq!(input.value(), "bc");
    }

    /// A modified character is not text: `Alt+d` used to type a `d` into the
    /// field, and every other `Ctrl` combination fell through to a letter
    /// shortcut (Defect B of issue #51). `Ctrl+U` is the one the editor claims.
    #[test]
    fn only_the_editors_own_combination_survives_a_modifier() {
        use ratatui::crossterm::event::{KeyEventKind, KeyEventState};

        let modified = |code, modifiers| KeyEvent {
            code,
            modifiers,
            kind: KeyEventKind::Press,
            state: KeyEventState::NONE,
        };

        let mut input = TextInput::new("hello");
        assert!(!input.apply_edit_key(modified(KeyCode::Char('d'), KeyModifiers::ALT)));
        assert!(!input.apply_edit_key(modified(KeyCode::Char('a'), KeyModifiers::CONTROL)));
        assert_eq!(input.value(), "hello", "a modified key was typed as text");

        assert!(input.apply_edit_key(modified(KeyCode::Char('!'), KeyModifiers::SHIFT)));
        assert_eq!(input.value(), "hello!", "Shift is part of typing");

        assert!(input.apply_edit_key(modified(KeyCode::Char('u'), KeyModifiers::CONTROL)));
        assert_eq!(input.value(), "", "Ctrl+U no longer clears the field");
    }

    #[test]
    fn max_length_is_enforced() {
        let mut input = TextInput::new("").with_max_length(2);
        for ch in "abcd".chars() {
            input.insert(ch);
        }
        assert_eq!(input.value(), "ab");
    }

    #[test]
    fn kill_to_start_clears_prefix() {
        let mut input = TextInput::new("hello");
        input.move_left();
        input.kill_to_start();
        assert_eq!(input.value(), "o");
        assert_eq!(input.cursor(), 0);
    }

    #[test]
    fn handles_multibyte_text() {
        let mut input = TextInput::new("héllo");
        input.move_home();
        input.move_right();
        input.delete();
        assert_eq!(input.value(), "hllo");
    }
}
