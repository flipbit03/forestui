//! Renaming a Claude session.

use super::{cycle_focus, edit_input, is_escape};
use crate::modal::{ModalOutcome, ModalResult};
use crate::ui::widgets::TextInput;
use ratatui::crossterm::event::{KeyCode, KeyEvent};

/// The longest name worth having: it becomes a tmux tab and a prompt-box
/// title, both of which truncate far sooner than this.
pub const MAX_SESSION_NAME_LENGTH: usize = 60;

/// Rename a Claude session, live or stopped.
///
/// One dialog for both cases; only the submit differs, and the dialog says
/// which mechanism will run so the user is never surprised by a tab renaming
/// itself (live) or not (stopped).
#[derive(Debug)]
pub struct RenameSessionModal {
    pub path: String,
    pub session_id: String,
    pub name: TextInput,
    /// The tmux window holding this session right now, if any. Some means the
    /// rename goes through the window; the sync plugin does the rest.
    pub live_window: Option<(String, String)>,
    pub error: String,
    /// One of the `FOCUS_*` constants; see [`RenameSessionModal`].
    pub focus: usize,
}

impl RenameSessionModal {
    /// The focus ring, in the order `ui/modals/rename_session.rs` draws it.
    pub const FOCUS_NAME: usize = 0;
    pub const FOCUS_SAVE: usize = 1;
    pub const FOCUS_CANCEL: usize = 2;
    pub const FIELDS: usize = Self::FOCUS_CANCEL + 1;

    pub fn new(
        path: String,
        session_id: String,
        current_name: String,
        live_window: Option<(String, String)>,
    ) -> Self {
        // The seed can be an unnamed session's first-prompt title, which runs
        // to 100 characters; the field's cap only gates *typed* input, so an
        // over-long seed is clipped here or Save would accept what typing
        // could never produce.
        let current_name: String = current_name.chars().take(MAX_SESSION_NAME_LENGTH).collect();
        Self {
            path,
            session_id,
            name: TextInput::new(current_name)
                .with_placeholder("session name")
                .with_max_length(MAX_SESSION_NAME_LENGTH),
            live_window,
            error: String::new(),
            focus: Self::FOCUS_NAME,
        }
    }

    fn save(&mut self) -> ModalOutcome {
        let name = self.name.value().trim().to_string();
        if name.is_empty() {
            self.error = "Name cannot be empty".into();
            return ModalOutcome::None;
        }
        // The name becomes a tmux window name, which reaches a shell via the
        // quoting in `services/tmux.rs` — but a control character would end a
        // startup-file line, so it is refused at the door like button labels.
        if name.chars().any(char::is_control) {
            self.error = "Name cannot contain control characters".into();
            return ModalOutcome::None;
        }
        ModalOutcome::Submit(ModalResult::SessionRenamed {
            path: self.path.clone(),
            session_id: self.session_id.clone(),
            name,
            live_window_id: self.live_window.as_ref().map(|(id, _)| id.clone()),
        })
    }

    pub(super) fn handle_key(&mut self, key: KeyEvent) -> ModalOutcome {
        if is_escape(key) {
            return ModalOutcome::Close;
        }
        if self.focus == Self::FOCUS_NAME && edit_input(&mut self.name, key) {
            self.error.clear();
            return ModalOutcome::None;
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
    use crate::modal::test_support::key;

    /// The rename dialog refuses what cannot become a name — empty, or text
    /// with control characters, which would end a startup-file line — and
    /// carries the live window through so the submit knows its mechanism.
    #[test]
    fn rename_session_validates_and_carries_the_mechanism() {
        let mut modal = RenameSessionModal::new(
            "/tmp/x".into(),
            "sess".into(),
            String::new(),
            Some(("@3".into(), "claude:wt".into())),
        );
        modal.focus = RenameSessionModal::FOCUS_SAVE;
        assert!(matches!(
            modal.handle_key(key(KeyCode::Enter)),
            ModalOutcome::None
        ));
        assert_eq!(modal.error, "Name cannot be empty");

        modal.name.set_value("bad\nname");
        modal.handle_key(key(KeyCode::Enter));
        assert!(modal.error.contains("control characters"));

        modal.name.set_value("  retry loop  ");
        let ModalOutcome::Submit(ModalResult::SessionRenamed {
            name,
            live_window_id,
            session_id,
            ..
        }) = modal.handle_key(key(KeyCode::Enter))
        else {
            panic!("a valid name must submit");
        };
        assert_eq!(name, "retry loop", "the name is trimmed");
        assert_eq!(live_window_id.as_deref(), Some("@3"));
        assert_eq!(session_id, "sess");

        // A stopped session submits with no window, which is the transcript
        // path on the other side.
        let mut stopped =
            RenameSessionModal::new("/tmp/x".into(), "sess".into(), "old".into(), None);
        stopped.focus = RenameSessionModal::FOCUS_SAVE;
        let ModalOutcome::Submit(ModalResult::SessionRenamed { live_window_id, .. }) =
            stopped.handle_key(key(KeyCode::Enter))
        else {
            panic!("a valid name must submit");
        };
        assert_eq!(live_window_id, None);
    }
}
