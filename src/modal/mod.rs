//! Modal dialogs: their state, focus model, and key handling.
//!
//! Each dialog has a file of its own, with the drawing in the file of the same
//! name under `ui/modals/`. Both name the same `FOCUS_*` constants.
//!
//! Modals live on an explicit stack (`Vec<Modal>`), because the settings flow
//! genuinely nests three deep: Settings → Custom Buttons → Edit Button. A child that closes with
//! a value hands it to its parent through [`Modal::receive_child`].

mod add_repository;
mod add_worktree;
mod agent_picker;
mod claude_integration;
mod confirm;
mod create_from_issue;
mod custom_buttons;
mod edit_button;
mod rename_session;
mod settings;
mod tab_picker;
mod theme_picker;

pub use add_repository::{AddKind, AddRepositoryModal};
pub use add_worktree::AddWorktreeModal;
pub use agent_picker::{AgentPickerKind, AgentPickerModal};
pub use claude_integration::ClaudeIntegrationModal;
pub use confirm::ConfirmModal;
pub use create_from_issue::CreateFromIssueModal;
pub use custom_buttons::CustomButtonsModal;
pub use edit_button::EditButtonModal;
#[cfg(test)]
pub use rename_session::MAX_SESSION_NAME_LENGTH;
pub use rename_session::RenameSessionModal;
pub use settings::{SettingsModal, SettingsTab};
pub use tab_picker::{TabPickerKind, TabPickerModal};
pub use theme_picker::ThemePickerModal;

use crate::models::{CustomClaudeButton, Settings};
use crate::text_input::{TextInput, is_plain_press, text_input_claims};
use ratatui::crossterm::event::{KeyCode, KeyEvent};
use uuid::Uuid;

/// Rows a bordered button takes. Drawing decides it, but it lives here: the
/// Settings dialog works out from it whether its page has room for a control
/// the focus could go to.
pub const BUTTON_HEIGHT: u16 = 3;

/// What the app must do after a modal handled a key.
#[derive(Debug)]
pub enum ModalOutcome {
    /// Nothing to do; the modal keeps the focus.
    None,
    /// Dismiss the top modal without a result.
    Close,
    /// Open a nested modal.
    Push(Box<Modal>),
    /// Dismiss the top modal and act on its result.
    Submit(ModalResult),
    /// Run a side effect; the modal stays open.
    Effect(ModalEffect),
}

#[derive(Debug, Clone)]
pub enum ModalEffect {
    /// `git fetch` in the given repository, then refresh the branch list.
    Fetch(String),
    /// Install, upgrade or remove the Claude Code integration. The
    /// dialog stays open and re-reads its status, so the result of the action
    /// is visible where the action was taken.
    ClaudePlugin(IntegrationAction),
}

/// What the integration dialog can do, given what is currently on disk.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum IntegrationAction {
    Install,
    /// An older forestui installed it.
    Upgrade,
    Reinstall,
    /// A newer forestui installed it. Only ever reached deliberately.
    Downgrade,
    Uninstall,
    Close,
}

impl IntegrationAction {
    pub fn label(self) -> &'static str {
        match self {
            IntegrationAction::Install => "Install",
            IntegrationAction::Upgrade => "Upgrade",
            IntegrationAction::Reinstall => "Reinstall",
            IntegrationAction::Downgrade => "Downgrade",
            IntegrationAction::Uninstall => "Uninstall",
            IntegrationAction::Close => "Close",
        }
    }

    pub fn is_destructive(self) -> bool {
        matches!(
            self,
            IntegrationAction::Uninstall | IntegrationAction::Downgrade
        )
    }
}

#[derive(Debug, Clone)]
pub enum ConfirmAction {
    DeleteWorktree(Uuid),
    /// Second-step confirm: the worktree was seen to hold uncommitted work.
    ForceDeleteWorktree(Uuid),
    RemoveRepository(Uuid),
    /// Stop tracking a workspace; its folder is never touched.
    RemoveWorkspace(Uuid),
    /// Permanently delete a Claude session's transcript. No undo — the dialog
    /// says so, and that is the design: a trash can nobody empties is clutter.
    DeleteClaudeSession {
        path: String,
        session_id: String,
        title: String,
    },
    /// The duplicate-open guard's offer: the session is already open in a tmux
    /// window, so jump there instead of starting a second Claude on the same
    /// transcript and letting the two halves diverge.
    SwitchToWindow {
        window_id: String,
        window_name: String,
    },
}

impl ConfirmAction {
    /// Label on the confirm button. Derived from the action so a construction
    /// site cannot pair a discard-your-work action with a bland "Delete"
    /// button.
    pub fn confirm_label(&self) -> &'static str {
        match self {
            ConfirmAction::ForceDeleteWorktree(_) => "Delete anyway",
            ConfirmAction::DeleteWorktree(_)
            | ConfirmAction::RemoveRepository(_)
            | ConfirmAction::DeleteClaudeSession { .. } => "Delete",
            ConfirmAction::RemoveWorkspace(_) => "Remove",
            ConfirmAction::SwitchToWindow { .. } => "Switch",
        }
    }

    /// Whether confirming destroys something. Drives the button's colour: a
    /// "Switch" painted destructive-red would warn against the safe choice.
    pub fn is_destructive(&self) -> bool {
        !matches!(self, ConfirmAction::SwitchToWindow { .. })
    }
}

#[derive(Debug, Clone)]
pub enum ModalResult {
    RepositoryAdded {
        path: String,
    },
    WorkspaceAdded {
        path: String,
        name: String,
    },
    WorktreeCreated {
        repo_id: Uuid,
        name: String,
        branch: String,
        new_branch: bool,
    },
    WorktreeFromIssue {
        repo_id: Uuid,
        name: String,
        branch: String,
        pull_first: bool,
        base_branch: Option<String>,
    },
    /// The dialog opened on `from` and was saved as `to`: what differs is what
    /// the user changed.
    SettingsSaved {
        from: Box<Settings>,
        to: Box<Settings>,
    },
    CustomButtonsSaved(Vec<CustomClaudeButton>),
    CustomButtonSaved(Box<CustomClaudeButton>),
    /// The theme picker committed a slug; the Settings modal underneath
    /// carries it into the settings it will save. `&'static` because every
    /// slug lives in `theme::THEMES` — a non-theme value is unrepresentable.
    ThemeChosen(&'static str),
    /// The spinner-style picker committed a slug from `agent_status::SPINNERS`.
    SpinnerChosen(&'static str),
    /// The spinner-speed picker committed a frame duration from
    /// `agent_status::SPEEDS_MS`.
    SpinnerSpeedChosen(u64),
    /// The tab-separator picker committed a validated separator.
    TabSeparatorChosen(String),
    /// The separator-colour picker committed a validated tmux colour (empty:
    /// the tab's own colour).
    TabColourChosen(String),
    Confirmed(ConfirmAction),
    /// The rename-session dialog committed a name. `live_window_id` decides
    /// the mechanism: a live session is renamed through its tmux window (the
    /// sync plugin carries it into the session), a stopped one by appending a
    /// `custom-title` record to its transcript.
    SessionRenamed {
        path: String,
        session_id: String,
        name: String,
        live_window_id: Option<String>,
    },
}

#[derive(Debug)]
pub enum Modal {
    AddRepository(AddRepositoryModal),
    AddWorktree(Box<AddWorktreeModal>),
    CreateFromIssue(Box<CreateFromIssueModal>),
    Settings(Box<SettingsModal>),
    CustomButtons(CustomButtonsModal),
    EditButton(Box<EditButtonModal>),
    ThemePicker(ThemePickerModal),
    AgentPicker(AgentPickerModal),
    TabPicker(Box<TabPickerModal>),
    ClaudeIntegration(ClaudeIntegrationModal),
    Confirm(ConfirmModal),
    RenameSession(RenameSessionModal),
}

impl Modal {
    pub fn handle_key(&mut self, key: KeyEvent) -> ModalOutcome {
        // Every modal below matches letter shortcuts on `KeyCode::Char` alone,
        // so without this `Ctrl+D` deleted a custom button and `Ctrl+Y`
        // answered a confirmation. Only the combinations a focused text field
        // claims get through — see [`is_plain_press`].
        if matches!(key.code, KeyCode::Char(_)) && !is_plain_press(key) && !text_input_claims(key) {
            return ModalOutcome::None;
        }

        match self {
            Modal::AddRepository(m) => m.handle_key(key),
            Modal::AddWorktree(m) => m.handle_key(key),
            Modal::CreateFromIssue(m) => m.handle_key(key),
            Modal::Settings(m) => m.handle_key(key),
            Modal::CustomButtons(m) => m.handle_key(key),
            Modal::EditButton(m) => m.handle_key(key),
            Modal::ThemePicker(m) => m.handle_key(key),
            Modal::AgentPicker(m) => m.handle_key(key),
            Modal::TabPicker(m) => m.handle_key(key),
            Modal::ClaudeIntegration(m) => m.handle_key(key),
            Modal::Confirm(m) => m.handle_key(key),
            Modal::RenameSession(m) => m.handle_key(key),
        }
    }

    /// Deliver a nested modal's result to its parent.
    pub fn receive_child(&mut self, result: &ModalResult) {
        match (self, result) {
            (Modal::Settings(parent), ModalResult::CustomButtonsSaved(buttons)) => {
                parent.custom_buttons = buttons.clone();
            }
            (Modal::Settings(parent), ModalResult::ThemeChosen(slug)) => {
                parent.theme_slug = slug;
            }
            (Modal::Settings(parent), ModalResult::SpinnerChosen(slug)) => {
                parent.agent_spinner = slug;
            }
            (Modal::Settings(parent), ModalResult::SpinnerSpeedChosen(ms)) => {
                parent.agent_spinner_ms = *ms;
            }
            (Modal::Settings(parent), ModalResult::TabSeparatorChosen(separator)) => {
                parent.tab_separator = separator.clone();
            }
            (Modal::Settings(parent), ModalResult::TabColourChosen(colour)) => {
                parent.tab_separator_colour = colour.clone();
            }
            (Modal::CustomButtons(parent), ModalResult::CustomButtonSaved(button)) => {
                parent.apply_edit((**button).clone());
            }
            _ => {}
        }
    }

    /// Move this modal's focus to `index`, as a click on that control does.
    /// Returns false when the modal refused: the control is not on screen
    /// any more (a Settings tab turned under a click), so the click must not
    /// go on to act on whatever has the focus instead.
    ///
    /// The list-style modals do not have a focus ring, so the index means the
    /// selected row for Custom Buttons and the choice for Confirm.
    pub fn set_focus(&mut self, index: usize) -> bool {
        match self {
            Modal::Settings(m) => return m.focus_control(index),
            Modal::AddRepository(m) => {
                if index == AddRepositoryModal::FOCUS_NAME && !m.shows_name() {
                    return false;
                }
                m.focus = index.min(AddRepositoryModal::FIELDS - 1)
            }
            Modal::AddWorktree(m) => m.focus = index.min(m.field_count() - 1),
            Modal::CreateFromIssue(m) => m.focus = index.min(CreateFromIssueModal::FIELDS - 1),
            Modal::EditButton(m) => m.focus = index.min(EditButtonModal::FIELDS - 1),
            Modal::ThemePicker(m) => m.select(index),
            Modal::AgentPicker(m) => m.select(index),
            Modal::TabPicker(m) => m.select(index),
            Modal::ClaudeIntegration(m) => m.set_focus(index),
            Modal::CustomButtons(m) => {
                if !m.buttons.is_empty() {
                    m.selected = index.min(m.buttons.len() - 1);
                }
            }
            // Confirm has two choices rather than a ring: 0 Cancel, 1 Delete.
            Modal::Confirm(m) => m.confirm_focused = index == 1,
            Modal::RenameSession(m) => m.focus = index.min(RenameSessionModal::FIELDS - 1),
        }
        true
    }

    /// Select a row in whichever list this modal shows, for a click on it.
    pub fn set_row(&mut self, row: usize) {
        match self {
            Modal::AddWorktree(m) => {
                let count = m.matches().len();
                if count > 0 {
                    m.search_index = row.min(count - 1);
                    // Picking a row commits it, the way Enter does from the
                    // keyboard. Only `search` is read by `selected_branch` and
                    // `can_create`, so highlighting alone left Create disabled
                    // and a mouse-only user with no way to choose a branch.
                    if let Some((branch, _)) = m.matches().into_iter().nth(m.search_index) {
                        m.search.set_value(branch);
                    }
                }
            }
            Modal::CustomButtons(m) if !m.buttons.is_empty() => {
                m.selected = row.min(m.buttons.len() - 1);
            }
            Modal::ThemePicker(m) => m.select(row),
            Modal::AgentPicker(m) => m.select(row),
            Modal::TabPicker(m) => m.select(row),
            // The tab bar's "rows" are its tabs.
            Modal::Settings(m) => m.select_tab(SettingsTab::from_index(row)),
            _ => {}
        }
    }

    /// Advance any spinner this modal owns. Returns whether something visible
    /// moved, so the caller knows the frame needs repainting.
    pub fn tick(&mut self) -> bool {
        if let Modal::CreateFromIssue(m) = self
            && m.is_fetching
        {
            m.spinner_index = (m.spinner_index + 1) % SPINNER.len();
            return true;
        }
        // The Settings dialog previews the chosen spinner on its Appearance
        // page and the pickers animate every candidate; their frames come from
        // the clock, so a repaint is all they need. Only while one of them is
        // on screen — the other Settings pages hold still.
        match self {
            Modal::AgentPicker(_) => true,
            Modal::Settings(m) => m.tab == SettingsTab::Appearance,
            _ => false,
        }
    }
}

pub const SPINNER: [char; 4] = ['|', '/', '-', '\\'];

fn is_escape(key: KeyEvent) -> bool {
    key.code == KeyCode::Esc
}

/// Cycle a focus index with Tab / Shift+Tab / Up / Down.
fn cycle_focus(focus: &mut usize, len: usize, key: KeyEvent) -> bool {
    if len == 0 {
        return false;
    }
    match key.code {
        KeyCode::Tab | KeyCode::Down => {
            *focus = (*focus + 1) % len;
            true
        }
        KeyCode::BackTab | KeyCode::Up => {
            *focus = if *focus == 0 { len - 1 } else { *focus - 1 };
            true
        }
        _ => false,
    }
}

/// Apply an editing key to a text input. Returns true when the key was consumed.
fn edit_input(input: &mut TextInput, key: KeyEvent) -> bool {
    input.apply_edit_key(key)
}

fn wrap_dec(index: usize, len: usize) -> usize {
    if index == 0 { len - 1 } else { index - 1 }
}

#[cfg(test)]
pub(super) mod test_support {
    use super::{ModalOutcome, ModalResult};
    use crate::models::Settings;
    use ratatui::crossterm::event::{KeyCode, KeyEvent, KeyEventKind, KeyModifiers};

    pub fn key(code: KeyCode) -> KeyEvent {
        KeyEvent {
            code,
            modifiers: KeyModifiers::NONE,
            kind: KeyEventKind::Press,
            state: ratatui::crossterm::event::KeyEventState::NONE,
        }
    }

    pub fn ctrl(code: KeyCode) -> KeyEvent {
        KeyEvent {
            modifiers: KeyModifiers::CONTROL,
            ..key(code)
        }
    }

    pub fn typed(text: &str) -> Vec<KeyEvent> {
        text.chars().map(|c| key(KeyCode::Char(c))).collect()
    }

    /// The settings a dialog's key saved.
    pub fn saved(outcome: ModalOutcome) -> Settings {
        match outcome {
            ModalOutcome::Submit(ModalResult::SettingsSaved { to, .. }) => *to,
            other => panic!("not saved: {other:?}"),
        }
    }
}

/// The settings changed under the open dialogs. What the user is editing in them
/// stays, the rest follows, and nothing they put back on closing is old. Returns
/// the theme to show, unless a picker is previewing one.
pub fn settings_changed(open: &mut [Modal], now: &Settings) -> Option<&'static str> {
    let mut theme = settings::theme_slug(now);
    let mut previewing = false;
    let mut buttons = None;
    for modal in open {
        match modal {
            Modal::Settings(dialog) => {
                let was = dialog.custom_buttons.clone();
                dialog.settings_changed(now);
                theme = dialog.theme_slug;
                buttons = Some((was, dialog.custom_buttons.clone()));
            }
            Modal::CustomButtons(list) => {
                if let Some((was, now)) = &buttons {
                    list.buttons_changed(was, now);
                }
            }
            Modal::ThemePicker(picker) => {
                picker.opened_with = theme;
                previewing = true;
            }
            _ => {}
        }
    }
    (!previewing).then_some(theme)
}

#[cfg(test)]
mod tests {
    use super::test_support::{ctrl, key, typed};
    use super::*;

    #[test]
    fn escape_closes_every_modal() {
        let mut modals: Vec<Modal> = vec![
            Modal::AddRepository(AddRepositoryModal::new()),
            Modal::Confirm(ConfirmModal::new(
                "t",
                "m",
                ConfirmAction::RemoveRepository(Uuid::new_v4()),
            )),
            Modal::Settings(Box::new(SettingsModal::new(&Settings::default()))),
            Modal::CustomButtons(CustomButtonsModal::new(vec![])),
            Modal::EditButton(Box::new(EditButtonModal::new(None, &[], None))),
            Modal::RenameSession(RenameSessionModal::new(
                "/tmp/x".into(),
                "sess".into(),
                "old name".into(),
                None,
            )),
        ];
        for modal in &mut modals {
            assert!(matches!(
                modal.handle_key(key(KeyCode::Esc)),
                ModalOutcome::Close
            ));
        }
    }

    /// The funnel in `Modal::handle_key`, for the same reason as the footer
    /// bindings (Defect B of issue #51): the modals match shortcuts on the
    /// character alone, so `Ctrl+D` used to delete the selected custom button.
    /// The one exception is the text editor's own `Ctrl+U`, which must still
    /// reach a focused field.
    #[test]
    fn modified_letters_never_fire_modal_shortcuts() {
        let make = |name: &str| CustomClaudeButton {
            label: name.into(),
            prefix: name.to_lowercase(),
            command: "claude".into(),
        };
        let mut modal = Modal::CustomButtons(CustomButtonsModal::new(vec![make("A"), make("B")]));
        for shortcut in ['d', 'a', 's', 'K', 'J'] {
            assert!(matches!(
                modal.handle_key(ctrl(KeyCode::Char(shortcut))),
                ModalOutcome::None
            ));
        }
        let Modal::CustomButtons(buttons) = &modal else {
            unreachable!("the modal was replaced");
        };
        assert_eq!(buttons.buttons.len(), 2, "a Ctrl combination deleted a row");
        assert_eq!(
            buttons.buttons[0].label, "A",
            "a Ctrl combination reordered"
        );

        let mut add = Modal::AddRepository(AddRepositoryModal::new());
        for event in typed("/tmp/repo") {
            add.handle_key(event);
        }
        add.handle_key(ctrl(KeyCode::Char('u')));
        let Modal::AddRepository(add) = &add else {
            unreachable!("the modal was replaced");
        };
        assert_eq!(add.path.value(), "", "Ctrl+U no longer reaches the field");
    }

    #[test]
    fn child_results_flow_to_the_parent() {
        let mut settings = Modal::Settings(Box::new(SettingsModal::new(&Settings::default())));
        let button = CustomClaudeButton {
            label: "Opus".into(),
            prefix: "opus".into(),
            command: "claude --model opus".into(),
        };
        settings.receive_child(&ModalResult::CustomButtonsSaved(vec![button.clone()]));
        if let Modal::Settings(m) = &settings {
            assert_eq!(m.custom_buttons.len(), 1);
            assert_eq!(m.buttons_summary(), "1 custom button configured");
        } else {
            panic!("wrong modal");
        }

        let mut parent = Modal::CustomButtons(CustomButtonsModal::new(vec![]));
        parent.receive_child(&ModalResult::CustomButtonSaved(Box::new(button)));
        if let Modal::CustomButtons(m) = &parent {
            assert_eq!(m.buttons.len(), 1);
        } else {
            panic!("wrong modal");
        }
    }
}
