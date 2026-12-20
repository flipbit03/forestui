//! Modal dialogs: their state, focus model, and key handling.
//!
//! Textual pushed modal *screens* and awaited their result. Here modals live on
//! an explicit stack (`Vec<Modal>`), because the settings flow genuinely nests
//! three deep: Settings → Custom Buttons → Edit Button. A child that closes with
//! a value hands it to its parent through [`Modal::receive_child`].

use crate::models::{
    CustomClaudeButton, GitHubIssue, MAX_BUTTON_LABEL_LENGTH, MAX_BUTTON_PREFIX_LENGTH,
    MAX_CLAUDE_COMMAND_LENGTH, Repository, Settings, derive_prefix, validate_button_label,
    validate_button_prefix, validate_claude_command,
};
use crate::ui::widgets::{TextInput, is_plain_press, text_input_claims};
use crate::util;
use ratatui::crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use std::path::PathBuf;
use uuid::Uuid;

pub const EDITORS: [(&str, &str); 10] = [
    ("VS Code", "code"),
    ("Cursor", "cursor"),
    ("Neovim (tmux)", "nvim"),
    ("Vim (tmux)", "vim"),
    ("Helix (tmux)", "hx"),
    ("Emacs TUI (tmux)", "emacs -nw"),
    ("PyCharm", "pycharm"),
    ("Sublime Text", "subl"),
    ("Nano (tmux)", "nano"),
    ("Micro (tmux)", "micro"),
];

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
    /// Install, upgrade, overwrite or remove the Claude Code integration. The
    /// dialog stays open and re-reads its status, so the result of the action
    /// is visible where the action was taken.
    ClaudePlugin(IntegrationAction),
}

/// What the integration dialog can do, given what is currently on disk.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum IntegrationAction {
    Install,
    /// An older forestui installed it; upgrading is not overwriting anyone's
    /// work, so it is offered plainly rather than as a warning.
    Upgrade,
    Reinstall,
    /// The shipped files were edited by hand. Only ever reached deliberately.
    Overwrite,
    Uninstall,
    Close,
}

impl IntegrationAction {
    pub fn label(self) -> &'static str {
        match self {
            IntegrationAction::Install => "Install",
            IntegrationAction::Upgrade => "Upgrade",
            IntegrationAction::Reinstall => "Reinstall",
            IntegrationAction::Overwrite => "Overwrite my edits",
            IntegrationAction::Uninstall => "Uninstall",
            IntegrationAction::Close => "Close",
        }
    }

    pub fn is_destructive(self) -> bool {
        matches!(
            self,
            IntegrationAction::Uninstall | IntegrationAction::Overwrite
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
    SettingsSaved(Box<Settings>),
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
        // claims get through — see `widgets::is_plain_press`.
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

// ---------------------------------------------------------------- Add repository

/// What a path in the add modal would become (issue #74 D5): a folder with
/// `.git` can only be a repository, any other directory only a workspace.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AddKind {
    Repository,
    Workspace,
}

/// The add modal's verdict on what has been typed so far.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AddStatus {
    pub message: String,
    /// What the path resolves to, once it names an existing directory.
    pub kind: Option<AddKind>,
    pub valid: bool,
}

/// The add modal's last verdict: the (path, name) it was for, and when.
type Evaluated = ((String, String), std::time::Instant, AddStatus);

/// One thing the forest already tracks, as the add modal checks against it.
#[derive(Debug, Clone)]
pub struct TrackedEntry {
    pub resolved: PathBuf,
    pub kind: &'static str,
    pub name: String,
}

/// The one "Add" modal behind `a`. The path decides the kind; a workspace also
/// gets a Name field, prefilled with the folder name and following the path
/// until the user edits it.
#[derive(Debug)]
pub struct AddRepositoryModal {
    pub path: TextInput,
    pub name: TextInput,
    /// Set once the user types into the Name field: from then on the name is
    /// theirs and no longer follows the path.
    pub name_edited: bool,
    /// One of the `FOCUS_*` constants; see [`AddRepositoryModal`].
    pub focus: usize,
    /// Paths already tracked (repositories, worktrees, workspaces — hidden
    /// ones too), resolved.
    pub tracked: Vec<TrackedEntry>,
    /// Names already used by repositories and workspaces, with their kind.
    pub names: Vec<(String, &'static str)>,
    /// Every tracked workspace's folder (resolved) and name: a repository
    /// directly inside one is already part of it (issue #74 R4).
    pub workspace_folders: Vec<(PathBuf, String)>,
    /// The last verdict, for the (path, name) it was worked out for.
    evaluated: std::cell::RefCell<Option<Evaluated>>,
}

impl Default for AddRepositoryModal {
    fn default() -> Self {
        Self::new()
    }
}

impl AddRepositoryModal {
    /// The focus ring, in the order `ui/modals.rs` draws it. These are the
    /// single definition of the contract between the two files: the renderer
    /// records a click region against the same constant `handle_key` matches on.
    /// `FOCUS_NAME` is skipped while the path is not a workspace.
    pub const FOCUS_PATH: usize = 0;
    pub const FOCUS_NAME: usize = 1;
    pub const FOCUS_ADD: usize = 2;
    pub const FOCUS_CANCEL: usize = 3;
    pub const FIELDS: usize = Self::FOCUS_CANCEL + 1;

    pub fn new() -> Self {
        Self {
            path: TextInput::new("").with_placeholder("Enter path or paste from clipboard..."),
            name: TextInput::new(""),
            name_edited: false,
            focus: Self::FOCUS_PATH,
            tracked: Vec::new(),
            names: Vec::new(),
            workspace_folders: Vec::new(),
            evaluated: std::cell::RefCell::new(None),
        }
    }

    /// A modal that knows what the forest already tracks, for the duplicate
    /// path and name checks.
    pub fn for_state(state: &crate::state::AppState) -> Self {
        let mut modal = Self::new();
        for repo in state.repositories() {
            modal.tracked.push(TrackedEntry {
                resolved: crate::state::resolve(&repo.source_path),
                kind: "repository",
                name: repo.name.clone(),
            });
            modal.names.push((repo.name.clone(), "repository"));
            for worktree in &repo.worktrees {
                modal.tracked.push(TrackedEntry {
                    resolved: crate::state::resolve(&worktree.path),
                    kind: "worktree",
                    name: format!("{}:{}", repo.name, worktree.name),
                });
            }
        }
        for workspace in state.workspaces() {
            modal.tracked.push(TrackedEntry {
                resolved: crate::state::resolve(&workspace.path),
                kind: "workspace",
                name: workspace.name.clone(),
            });
            modal.names.push((workspace.name.clone(), "workspace"));
            modal.workspace_folders.push((
                crate::state::resolve(&workspace.path),
                workspace.name.clone(),
            ));
        }
        modal
    }

    /// The folder name of the typed path, the Name field's default.
    fn folder_name(&self) -> String {
        let path = util::expanduser(self.path.value().trim_end_matches('/'));
        path.file_name()
            .map(|n| n.to_string_lossy().to_string())
            .unwrap_or_default()
    }

    /// The workspace name that would be added: the user's, once they edited
    /// it, else the folder name.
    pub fn effective_name(&self) -> String {
        let name = if self.name_edited {
            self.name.value().to_string()
        } else {
            self.folder_name()
        };
        // Trimmed here, so the uniqueness check compares exactly what
        // `add_workspace` will store.
        name.trim().to_string()
    }

    /// Whether the Name field is on screen and in the focus ring.
    pub fn shows_name(&self) -> bool {
        self.evaluate().kind == Some(AddKind::Workspace)
    }

    /// Validation message shown under the input, the kind the path resolves
    /// to, and whether it can be added.
    pub fn evaluate(&self) -> AddStatus {
        // Drawing and every key ask, and the answer touches the disk: keep
        // it per (path, name), and for half a second at most, so a folder
        // that changes while the modal is open (a `.git` appearing) still
        // shows within a moment.
        let key = (self.path.value().to_string(), self.effective_name());
        if let Some((cached_key, at, status)) = self.evaluated.borrow().as_ref()
            && *cached_key == key
            && at.elapsed() < std::time::Duration::from_millis(500)
            && !cfg!(test)
        {
            return status.clone();
        }
        let status = self.evaluate_now();
        *self.evaluated.borrow_mut() = Some((key, std::time::Instant::now(), status.clone()));
        status
    }

    fn evaluate_now(&self) -> AddStatus {
        let fail = |message: String, kind| AddStatus {
            message,
            kind,
            valid: false,
        };
        let raw = self.path.value();
        if raw.is_empty() {
            return fail(String::new(), None);
        }
        let path = util::expanduser(raw);
        if !path.exists() {
            return fail("Path does not exist".into(), None);
        }
        if !path.is_dir() {
            return fail("Path is not a directory".into(), None);
        }
        // A bare repository (HEAD, objects/, refs/ and no `.git`) is git's
        // admin folder, not a place to run agents in — and not a repository
        // forestui can open either. Refused, as before workspaces existed.
        if path.join("HEAD").is_file()
            && path.join("objects").is_dir()
            && path.join("refs").is_dir()
        {
            return fail(
                "A bare git repository — add its checkout or one of its worktrees".into(),
                None,
            );
        }
        let resolved = crate::state::resolve(raw);
        let kind = if path.join(".git").exists() {
            AddKind::Repository
        } else {
            AddKind::Workspace
        };
        // A repository directly inside a tracked workspace is part of its
        // tree (issue #74 R4) — said first, since the workspace's scan has
        // usually tracked it already; a deeper one is not, and may be added
        // on its own.
        if kind == AddKind::Repository
            && path.join(".git").is_dir()
            && let Some((_, name)) = self
                .workspace_folders
                .iter()
                .find(|(folder, _)| resolved.parent() == Some(folder.as_path()))
        {
            return fail(format!("Part of workspace '{name}'"), Some(kind));
        }
        if let Some(entry) = self.tracked.iter().find(|t| t.resolved == resolved) {
            return fail(
                format!("Already tracked as {} '{}'", entry.kind, entry.name),
                Some(kind),
            );
        }
        match kind {
            AddKind::Repository => {
                // Allowed (a repository has no name to change), but said: its
                // windows would share a name with the workspace's.
                let name = self.folder_name();
                let message = match self.names.iter().find(|(n, _)| *n == name) {
                    Some((_, used_by)) => {
                        format!("Adds a Repository: {name} (a {used_by} is also called {name})")
                    }
                    None => format!("Adds a Repository: {name}"),
                };
                AddStatus {
                    message,
                    kind: Some(kind),
                    valid: true,
                }
            }
            AddKind::Workspace => {
                let name = self.effective_name();
                if let Some(problem) = crate::models::validate_workspace_name(&name) {
                    return fail(problem, Some(kind));
                }
                if let Some((_, used_by)) = self.names.iter().find(|(n, _)| *n == name) {
                    return fail(
                        format!("Name already in use by {used_by} '{name}'"),
                        Some(kind),
                    );
                }
                AddStatus {
                    message: "Adds a Workspace".into(),
                    kind: Some(kind),
                    valid: true,
                }
            }
        }
    }

    fn submit(&self) -> ModalOutcome {
        let status = self.evaluate();
        if !status.valid {
            return ModalOutcome::None;
        }
        let path = util::expanduser(self.path.value())
            .to_string_lossy()
            .to_string();
        match status.kind {
            Some(AddKind::Workspace) => ModalOutcome::Submit(ModalResult::WorkspaceAdded {
                path,
                name: self.effective_name(),
            }),
            _ => ModalOutcome::Submit(ModalResult::RepositoryAdded { path }),
        }
    }

    /// Keep the Name field showing the folder name while the user has not
    /// made the name their own.
    fn follow_path(&mut self) {
        if !self.name_edited {
            let name = self.folder_name();
            if self.name.value() != name {
                self.name.set_value(name);
            }
        }
    }

    /// Move the focus one step, skipping the Name field while it is hidden.
    fn step_focus(&mut self, key: KeyEvent) -> bool {
        let ring: Vec<usize> = (0..Self::FIELDS)
            .filter(|&f| f != Self::FOCUS_NAME || self.shows_name())
            .collect();
        let mut index = ring.iter().position(|&f| f == self.focus).unwrap_or(0);
        if !cycle_focus(&mut index, ring.len(), key) {
            return false;
        }
        self.focus = ring[index];
        true
    }

    fn handle_key(&mut self, key: KeyEvent) -> ModalOutcome {
        if is_escape(key) {
            return ModalOutcome::Close;
        }
        // The Name field can disappear under the focus (the folder became a
        // repository while the modal was open): never edit a hidden field.
        if self.focus == Self::FOCUS_NAME && !self.shows_name() {
            self.focus = Self::FOCUS_PATH;
        }
        // While editing the path, arrows move the cursor rather than the focus.
        if self.focus == Self::FOCUS_PATH && edit_input(&mut self.path, key) {
            self.follow_path();
            return ModalOutcome::None;
        }
        if self.focus == Self::FOCUS_NAME {
            let before = self.name.value().to_string();
            if edit_input(&mut self.name, key) {
                if self.name.value() != before {
                    self.name_edited = true;
                }
                return ModalOutcome::None;
            }
        }
        if self.step_focus(key) {
            return ModalOutcome::None;
        }
        match (self.focus, key.code) {
            (Self::FOCUS_PATH | Self::FOCUS_NAME | Self::FOCUS_ADD, KeyCode::Enter) => {
                self.submit()
            }
            (Self::FOCUS_CANCEL, KeyCode::Enter) => ModalOutcome::Close,
            _ => ModalOutcome::None,
        }
    }
}

// ------------------------------------------------------------------ Add worktree

#[derive(Debug)]
pub struct AddWorktreeModal {
    pub repo_id: Uuid,
    pub repo_name: String,
    pub branches: Vec<String>,
    pub remotes: Vec<String>,
    pub forest_dir: PathBuf,
    pub branch_prefix: String,
    pub name: TextInput,
    pub branch: TextInput,
    pub search: TextInput,
    pub new_branch: bool,
    pub search_index: usize,
    pub error: String,
    /// One of the `FOCUS_*` constants, or [`AddWorktreeModal::create_index`] /
    /// [`AddWorktreeModal::cancel_index`], whose positions depend on the mode.
    pub focus: usize,
}

impl AddWorktreeModal {
    /// The fixed head of the focus ring. Create and Cancel follow, but their
    /// indices move with the mode — the results list only exists while an
    /// existing branch is being picked — so they are methods, not constants.
    pub const FOCUS_NAME: usize = 0;
    pub const FOCUS_MODE: usize = 1;
    pub const FOCUS_BRANCH: usize = 2;
    pub const FOCUS_RESULTS: usize = 3;

    pub fn new(
        repo: &Repository,
        branches: Vec<String>,
        remotes: Vec<String>,
        forest_dir: PathBuf,
        branch_prefix: String,
    ) -> Self {
        Self {
            repo_id: repo.id,
            repo_name: repo.name.clone(),
            branches,
            remotes,
            forest_dir,
            branch_prefix: branch_prefix.clone(),
            name: TextInput::new("").with_placeholder("my-feature"),
            branch: TextInput::new("").with_placeholder(format!("{branch_prefix}my-feature")),
            search: TextInput::new("").with_placeholder("Start typing to search branches..."),
            new_branch: true,
            search_index: 0,
            error: String::new(),
            focus: Self::FOCUS_NAME,
        }
    }

    pub fn field_count(&self) -> usize {
        // The fixed head, then Create and Cancel; the results list sits between
        // them only while an existing branch is being picked.
        let head = Self::FOCUS_BRANCH + 1;
        head + usize::from(!self.new_branch) + 2
    }

    pub fn create_index(&self) -> usize {
        self.field_count() - 2
    }

    pub fn cancel_index(&self) -> usize {
        self.field_count() - 1
    }

    /// Index of the results list, which only exists in existing-branch mode.
    fn results_index(&self) -> Option<usize> {
        if self.new_branch {
            None
        } else {
            Some(Self::FOCUS_RESULTS)
        }
    }

    pub fn matches(&self) -> Vec<(String, f64)> {
        util::fuzzy_match_branches(
            self.search.value(),
            &self.branches,
            &self.remotes,
            util::MAX_DROPDOWN_RESULTS,
        )
    }

    /// Sanitised worktree name: alphanumerics, `-` and `_` only.
    pub fn sanitized_name(&self) -> String {
        self.name
            .value()
            .chars()
            .filter(|c| c.is_alphanumeric() || *c == '-' || *c == '_')
            .collect()
    }

    pub fn path_preview(&self) -> Option<PathBuf> {
        let name = self.sanitized_name();
        if name.is_empty() {
            return None;
        }
        Some(self.forest_dir.join(&self.repo_name).join(name))
    }

    pub fn selected_branch(&self) -> String {
        if self.new_branch {
            self.branch.value().to_string()
        } else {
            self.search.value().to_string()
        }
    }

    /// The Create control is disabled when an existing branch is not real.
    pub fn can_create(&self) -> bool {
        if self.new_branch {
            return true;
        }
        let branch = self.selected_branch();
        self.branches.contains(&branch)
    }

    fn set_mode(&mut self, new_branch: bool) {
        self.new_branch = new_branch;
        self.focus = self.focus.min(self.field_count() - 1);
        self.error.clear();
    }

    fn submit(&mut self) -> ModalOutcome {
        let name = self.sanitized_name();
        if name.is_empty() {
            self.error = "Worktree name is required".into();
            return ModalOutcome::None;
        }
        let branch = self.selected_branch();
        if branch.is_empty() {
            self.error = "Branch name is required".into();
            return ModalOutcome::None;
        }
        if !self.new_branch && !self.branches.contains(&branch) {
            self.error = format!("Branch '{branch}' does not exist");
            return ModalOutcome::None;
        }
        if let Some(path) = self.path_preview()
            && path.exists()
        {
            self.error = "Worktree path already exists".into();
            return ModalOutcome::None;
        }
        ModalOutcome::Submit(ModalResult::WorktreeCreated {
            repo_id: self.repo_id,
            name,
            branch,
            new_branch: self.new_branch,
        })
    }

    fn handle_key(&mut self, key: KeyEvent) -> ModalOutcome {
        if is_escape(key) {
            return ModalOutcome::Close;
        }

        // Text editing takes precedence while a field has focus.
        if self.focus == Self::FOCUS_NAME && edit_input(&mut self.name, key) {
            self.error.clear();
            // A new branch name tracks the worktree name.
            if self.new_branch {
                self.branch
                    .set_value(format!("{}{}", self.branch_prefix, self.sanitized_name()));
            }
            return ModalOutcome::None;
        }
        if self.focus == Self::FOCUS_BRANCH {
            let input = if self.new_branch {
                &mut self.branch
            } else {
                &mut self.search
            };
            if edit_input(input, key) {
                self.error.clear();
                self.search_index = 0;
                return ModalOutcome::None;
            }
        }

        // The results list owns Up/Down when it has focus.
        if self.results_index() == Some(self.focus) {
            let count = self.matches().len();
            match key.code {
                KeyCode::Up => {
                    self.search_index = self.search_index.saturating_sub(1);
                    return ModalOutcome::None;
                }
                KeyCode::Down => {
                    if count > 0 {
                        self.search_index = (self.search_index + 1).min(count - 1);
                    }
                    return ModalOutcome::None;
                }
                KeyCode::Enter => {
                    if let Some((branch, _)) = self.matches().into_iter().nth(self.search_index) {
                        self.search.set_value(branch);
                    }
                    return ModalOutcome::None;
                }
                _ => {}
            }
        }

        if self.focus == Self::FOCUS_MODE {
            match key.code {
                KeyCode::Left => {
                    self.set_mode(true);
                    return ModalOutcome::None;
                }
                KeyCode::Right => {
                    self.set_mode(false);
                    return ModalOutcome::None;
                }
                KeyCode::Enter | KeyCode::Char(' ') => {
                    let next = !self.new_branch;
                    self.set_mode(next);
                    return ModalOutcome::None;
                }
                _ => {}
            }
        }

        let field_count = self.field_count();
        if cycle_focus(&mut self.focus, field_count, key) {
            return ModalOutcome::None;
        }

        if key.code == KeyCode::Enter {
            if self.focus == self.cancel_index() {
                return ModalOutcome::Close;
            }
            if self.focus == self.create_index()
                || self.focus == Self::FOCUS_NAME
                || self.focus == Self::FOCUS_BRANCH
            {
                if !self.can_create() {
                    self.error = format!("Branch '{}' does not exist", self.selected_branch());
                    return ModalOutcome::None;
                }
                return self.submit();
            }
        }
        ModalOutcome::None
    }
}

// -------------------------------------------------------- Create worktree from issue

#[derive(Debug)]
pub struct CreateFromIssueModal {
    pub repo_id: Uuid,
    pub repo_name: String,
    pub repo_path: String,
    pub issue_number: i64,
    pub issue_title: String,
    pub branches: Vec<String>,
    pub remotes: Vec<String>,
    pub forest_dir: PathBuf,
    pub name: TextInput,
    pub branch: TextInput,
    pub base_branch: TextInput,
    pub pull_first: bool,
    pub is_fetching: bool,
    pub spinner_index: usize,
    /// One of the `FOCUS_*` constants; see [`CreateFromIssueModal`].
    pub focus: usize,
}

impl CreateFromIssueModal {
    /// The focus ring, in the order `ui/modals.rs` draws it.
    pub const FOCUS_NAME: usize = 0;
    pub const FOCUS_BRANCH: usize = 1;
    pub const FOCUS_BASE: usize = 2;
    pub const FOCUS_FETCH: usize = 3;
    pub const FOCUS_PULL: usize = 4;
    pub const FOCUS_CREATE: usize = 5;
    pub const FOCUS_CANCEL: usize = 6;
    pub const FIELDS: usize = Self::FOCUS_CANCEL + 1;

    pub fn new(
        repo: &Repository,
        issue: &GitHubIssue,
        branches: Vec<String>,
        remotes: Vec<String>,
        forest_dir: PathBuf,
        branch_prefix: &str,
        current_branch: &str,
    ) -> Self {
        let issue_branch = issue.branch_name();
        let base = default_base_branch(&branches, &remotes, current_branch);
        Self {
            repo_id: repo.id,
            repo_name: repo.name.clone(),
            repo_path: repo.source_path.clone(),
            issue_number: issue.number,
            issue_title: issue.title.clone(),
            branches,
            remotes,
            forest_dir,
            name: TextInput::new(issue_branch.clone()).with_placeholder("worktree-name"),
            branch: TextInput::new(format!("{branch_prefix}{issue_branch}"))
                .with_placeholder("feat/branch-name"),
            base_branch: TextInput::new(base).with_placeholder("origin/main"),
            pull_first: true,
            is_fetching: false,
            spinner_index: 0,
            focus: Self::FOCUS_NAME,
        }
    }

    pub fn path_preview(&self) -> PathBuf {
        self.forest_dir
            .join(&self.repo_name)
            .join(self.name.value())
    }

    /// The inline suggestion shown after the typed base branch.
    pub fn base_suggestion(&self) -> Option<String> {
        let value = self.base_branch.value();
        if value.is_empty() {
            return None;
        }
        util::fuzzy_match_branches(value, &self.branches, &self.remotes, 1)
            .into_iter()
            .next()
            .map(|(b, _)| b)
    }

    pub fn can_create(&self) -> bool {
        let base = self.base_branch.value();
        base.is_empty() || self.branches.iter().any(|b| b == base)
    }

    /// Apply a refreshed branch list after a fetch.
    pub fn update_branches(&mut self, branches: Vec<String>, remotes: Vec<String>, current: &str) {
        self.is_fetching = false;
        self.branches = branches;
        self.remotes = remotes;
        let base = self.base_branch.value().to_string();
        if base.is_empty() || !self.branches.contains(&base) {
            let next = default_base_branch(&self.branches, &self.remotes, current);
            self.base_branch.set_value(next);
        }
    }

    pub fn fetch_failed(&mut self) {
        self.is_fetching = false;
    }

    fn handle_key(&mut self, key: KeyEvent) -> ModalOutcome {
        if is_escape(key) {
            return ModalOutcome::Close;
        }

        let editable = match self.focus {
            Self::FOCUS_NAME => Some(&mut self.name),
            Self::FOCUS_BRANCH => Some(&mut self.branch),
            Self::FOCUS_BASE => Some(&mut self.base_branch),
            _ => None,
        };
        if let Some(input) = editable
            && edit_input(input, key)
        {
            return ModalOutcome::None;
        }

        if self.focus == Self::FOCUS_BASE
            && key.code == KeyCode::Right
            && let Some(suggestion) = self.base_suggestion()
        {
            self.base_branch.set_value(suggestion);
            return ModalOutcome::None;
        }

        if cycle_focus(&mut self.focus, Self::FIELDS, key) {
            return ModalOutcome::None;
        }

        match (self.focus, key.code) {
            (Self::FOCUS_FETCH, KeyCode::Enter) => {
                if self.is_fetching {
                    return ModalOutcome::None;
                }
                self.is_fetching = true;
                self.spinner_index = 0;
                ModalOutcome::Effect(ModalEffect::Fetch(self.repo_path.clone()))
            }
            (Self::FOCUS_PULL, KeyCode::Enter) | (Self::FOCUS_PULL, KeyCode::Char(' ')) => {
                self.pull_first = !self.pull_first;
                ModalOutcome::None
            }
            (Self::FOCUS_CANCEL, KeyCode::Enter) => ModalOutcome::Close,
            (_, KeyCode::Enter) => {
                if self.name.is_empty() || self.branch.is_empty() || !self.can_create() {
                    return ModalOutcome::None;
                }
                let base = self.base_branch.value().to_string();
                ModalOutcome::Submit(ModalResult::WorktreeFromIssue {
                    repo_id: self.repo_id,
                    name: self.name.value().to_string(),
                    branch: self.branch.value().to_string(),
                    pull_first: self.pull_first,
                    base_branch: if base.is_empty() { None } else { Some(base) },
                })
            }
            _ => ModalOutcome::None,
        }
    }
}

/// Prefer `<remote>/<current>` when it exists, then the local branch, then the
/// first branch in the list.
pub fn default_base_branch(branches: &[String], remotes: &[String], current: &str) -> String {
    for remote in remotes {
        let candidate = format!("{remote}/{current}");
        if branches.contains(&candidate) {
            return candidate;
        }
    }
    if branches.iter().any(|b| b == current) {
        return current.to_string();
    }
    branches.first().cloned().unwrap_or_default()
}

// ---------------------------------------------------------------------- Settings

/// The Settings dialog's pages, left to right. Each holds settings that
/// belong together; nothing shares a row with an unrelated neighbour.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum SettingsTab {
    #[default]
    General,
    Appearance,
    Claude,
    Terminal,
}

impl SettingsTab {
    pub const ALL: [SettingsTab; 4] = [
        SettingsTab::General,
        SettingsTab::Appearance,
        SettingsTab::Claude,
        SettingsTab::Terminal,
    ];

    pub fn label(self) -> &'static str {
        match self {
            Self::General => "General",
            Self::Appearance => "Appearance",
            Self::Claude => "Claude",
            Self::Terminal => "Terminal",
        }
    }

    pub fn index(self) -> usize {
        Self::ALL.iter().position(|t| *t == self).unwrap_or(0)
    }

    pub fn from_index(index: usize) -> Self {
        Self::ALL[index % Self::ALL.len()]
    }

    fn step(self, forward: bool) -> Self {
        let len = Self::ALL.len();
        let index = self.index();
        Self::from_index(if forward { index + 1 } else { index + len - 1 })
    }

    /// This page's controls, in the order `ui/modals.rs` draws them.
    pub fn controls(self) -> &'static [usize] {
        match self {
            Self::General => &[SettingsModal::FOCUS_EDITOR, SettingsModal::FOCUS_PREFIX],
            Self::Appearance => &[
                SettingsModal::FOCUS_THEME,
                SettingsModal::FOCUS_SPINNER,
                SettingsModal::FOCUS_SPEED,
                SettingsModal::FOCUS_TAB_DIM,
                SettingsModal::FOCUS_TAB_POSITION,
                SettingsModal::FOCUS_TAB_SEPARATOR,
                SettingsModal::FOCUS_TAB_COLOUR,
            ],
            Self::Claude => &[
                SettingsModal::FOCUS_INTEGRATION,
                SettingsModal::FOCUS_REMOTE_CONTROL,
                SettingsModal::FOCUS_MANAGE,
            ],
            Self::Terminal => &[SettingsModal::FOCUS_HOSTNAME, SettingsModal::FOCUS_PROGRESS],
        }
    }
}

#[derive(Debug)]
pub struct SettingsModal {
    pub editor_index: usize,
    /// Slug of the theme this dialog will save. The *active* theme may run
    /// ahead of it while the picker previews; Save persists this, Cancel
    /// restores the theme the dialog opened with.
    pub theme_slug: &'static str,
    /// What was active when the dialog opened, for the Cancel path.
    opened_with_theme: &'static str,
    pub branch_prefix: TextInput,
    pub custom_buttons: Vec<CustomClaudeButton>,
    /// Start Claude sessions with `--remote-control`.
    pub remote_control: bool,
    /// Spinner style slug, from `agent_status::SPINNERS`.
    pub agent_spinner: &'static str,
    /// Spinner frame duration, from `agent_status::SPEEDS_MS`.
    pub agent_spinner_ms: u64,
    /// OSC 9;4 progress in the outer terminal's tab: `None` is auto.
    pub agent_terminal_progress: Option<bool>,
    /// The machine's short name in the outer terminal title.
    pub title_hostname: bool,
    /// The tab look. Nothing reaches tmux until Save: the preview on the
    /// Appearance page is drawn by forestui itself, so Cancel has nothing
    /// to undo.
    pub tab_tag_dim: bool,
    pub tab_icon_position: crate::services::tmux_status::IconPosition,
    /// Always a valid separator and colour: the settings file's values are
    /// checked on load, and the pickers only return valid ones.
    pub tab_separator: String,
    pub tab_separator_colour: String,
    /// Not shown here — it is set by dragging the divider — but carried
    /// through, so saving the dialog keeps the width (issue #74 R12).
    pub sidebar_width: u16,
    /// Carried through like `sidebar_width`: no control here, but saving
    /// the dialog must not undo an uninstall's opt-out (or an install's
    /// clearing of it).
    pub claude_plugin_opted_out: bool,
    /// The short hostname, read once when the dialog opens, for the help
    /// text that previews the title — never from the draw path.
    pub hostname: Option<String>,
    /// Snapshot, not a live read. The renderer runs on every frame, and asking
    /// on each one meant three file reads and three digests per repaint — I/O
    /// in a draw path, which stutters visibly on a slow or networked home.
    /// Refreshed when this dialog opens and whenever the integration dialog it
    /// opens is dismissed.
    pub integration_status: crate::services::claude_plugin::Status,
    /// The page on show. Switching keeps every unsaved edit: one Save covers
    /// all of them.
    pub tab: SettingsTab,
    /// The first section drawn when the page is taller than the terminal
    /// allows. Only the renderer knows what fits, so it owns this: it moves
    /// the window just enough to show the focused section, and leaves it
    /// alone otherwise.
    pub scroll: std::cell::Cell<usize>,
    /// Rows the renderer last had for the page. Below
    /// [`SettingsModal::MIN_PAGE_ROWS`] no section fits, so the page's
    /// controls leave the focus ring rather than take keys while unseen.
    /// Unknown until the first frame, and then reachable.
    pub page_rows: std::cell::Cell<u16>,
    /// One of the `FOCUS_*` constants; see [`SettingsModal`]. Always one the
    /// current page's [`SettingsModal::ring`] holds.
    pub focus: usize,
}

impl SettingsModal {
    /// Every control of every page. The renderer records clicks against the
    /// same constants `handle_key` matches on; [`SettingsTab::controls`] says
    /// which of them a page shows.
    pub const FOCUS_TABS: usize = 0;
    pub const FOCUS_EDITOR: usize = 1;
    pub const FOCUS_PREFIX: usize = 2;
    pub const FOCUS_THEME: usize = 3;
    pub const FOCUS_SPINNER: usize = 4;
    pub const FOCUS_SPEED: usize = 5;
    pub const FOCUS_INTEGRATION: usize = 6;
    pub const FOCUS_REMOTE_CONTROL: usize = 7;
    pub const FOCUS_MANAGE: usize = 8;
    pub const FOCUS_HOSTNAME: usize = 9;
    pub const FOCUS_PROGRESS: usize = 10;
    pub const FOCUS_TAB_DIM: usize = 11;
    pub const FOCUS_TAB_POSITION: usize = 12;
    pub const FOCUS_TAB_SEPARATOR: usize = 13;
    pub const FOCUS_TAB_COLOUR: usize = 14;
    pub const FOCUS_SAVE: usize = 15;
    pub const FOCUS_CANCEL: usize = 16;

    pub fn new(settings: &Settings) -> Self {
        // Resolve an unknown slug to the default once, here, so the dialog
        // and the picker only ever see valid themes.
        let theme_slug = crate::theme::by_slug(&settings.theme_name)
            .unwrap_or(&crate::theme::THEMES[0])
            .slug;
        let look = crate::services::tmux_status::TabLook::from_settings(settings);
        Self {
            editor_index: EDITORS
                .iter()
                .position(|(_, cmd)| *cmd == settings.default_editor)
                .unwrap_or(0),
            opened_with_theme: theme_slug,
            theme_slug,
            branch_prefix: TextInput::new(settings.branch_prefix.clone()).with_placeholder("feat/"),
            custom_buttons: settings.custom_buttons.clone(),
            remote_control: settings.remote_control,
            agent_spinner: crate::agent_status::spinner(&settings.agent_spinner).slug,
            agent_spinner_ms: crate::agent_status::speed(settings.agent_spinner_ms),
            agent_terminal_progress: settings.agent_terminal_progress,
            title_hostname: settings.title_hostname,
            tab_tag_dim: look.dim,
            tab_icon_position: look.position,
            tab_separator: look.separator,
            tab_separator_colour: look.colour,
            sidebar_width: settings.sidebar_width,
            claude_plugin_opted_out: settings.claude_plugin_opted_out,
            hostname: crate::util::short_hostname(),
            integration_status: crate::services::claude_plugin::status(),
            tab: SettingsTab::General,
            scroll: std::cell::Cell::new(0),
            page_rows: std::cell::Cell::new(u16::MAX),
            // On the tab bar, where Left/Right already switch pages — the
            // first thing the dialog teaches is that it has more than one.
            focus: Self::FOCUS_TABS,
        }
    }

    /// The focus ring of the current page: the tab bar, the page's
    /// controls, then Save and Cancel.
    pub fn ring(&self) -> Vec<usize> {
        let page: &[usize] = if self.page_reachable() {
            self.tab.controls()
        } else {
            &[]
        };
        std::iter::once(Self::FOCUS_TABS)
            .chain(page.iter().copied())
            .chain([Self::FOCUS_SAVE, Self::FOCUS_CANCEL])
            .collect()
    }

    /// The fewest rows that show any section: its header and its control.
    pub const MIN_PAGE_ROWS: u16 = 1 + crate::ui::widgets::BUTTON_HEIGHT;

    /// Whether the page has room to show the focused section — any section.
    pub fn page_reachable(&self) -> bool {
        self.page_rows.get() >= Self::MIN_PAGE_ROWS
    }

    /// Show `tab`, with the focus on the tab bar: whatever was focused before
    /// may not be on the new page.
    pub fn select_tab(&mut self, tab: SettingsTab) {
        self.tab = tab;
        self.focus = Self::FOCUS_TABS;
        self.scroll.set(0);
    }

    /// Focus `index`, as a click does — only if the current page shows it.
    /// Returns whether it did.
    pub fn focus_control(&mut self, index: usize) -> bool {
        let shown = self.ring().contains(&index);
        if shown {
            self.focus = index;
        }
        shown
    }

    pub fn buttons_summary(&self) -> String {
        match self.custom_buttons.len() {
            0 => "No custom buttons configured".into(),
            1 => "1 custom button configured".into(),
            n => format!("{n} custom buttons configured"),
        }
    }

    fn to_settings(&self) -> Settings {
        Settings {
            default_editor: EDITORS[self.editor_index].1.to_string(),
            branch_prefix: self.branch_prefix.value().to_string(),
            theme_name: self.theme_slug.to_string(),
            custom_buttons: self.custom_buttons.clone(),
            remote_control: self.remote_control,
            agent_spinner: self.agent_spinner.to_string(),
            agent_spinner_ms: self.agent_spinner_ms,
            agent_terminal_progress: self.agent_terminal_progress,
            title_hostname: self.title_hostname,
            tab_tag_dim: self.tab_tag_dim,
            tab_icon_position: self.tab_icon_position.slug().to_string(),
            tab_separator: self.tab_separator.clone(),
            tab_separator_colour: self.tab_separator_colour.clone(),
            sidebar_width: self.sidebar_width,
            claude_plugin_opted_out: self.claude_plugin_opted_out,
        }
    }

    /// The tab look this dialog would save, for its preview.
    pub fn tab_look(&self) -> crate::services::tmux_status::TabLook {
        crate::services::tmux_status::TabLook {
            dim: self.tab_tag_dim,
            position: self.tab_icon_position,
            separator: self.tab_separator.clone(),
            colour: self.tab_separator_colour.clone(),
        }
    }

    /// Closing without saving abandons any theme the picker applied — the
    /// live preview must not outlive the dialog it was previewed in.
    fn close_without_saving(&self) -> ModalOutcome {
        crate::theme::set_active(self.opened_with_theme);
        ModalOutcome::Close
    }

    fn handle_key(&mut self, key: KeyEvent) -> ModalOutcome {
        if is_escape(key) {
            return self.close_without_saving();
        }
        // The terminal shrank under a focused control: it is not on screen,
        // so it must not take the key — the branch-prefix input would edit
        // text nobody can see. Back to the tab bar.
        if !self.ring().contains(&self.focus) {
            self.focus = Self::FOCUS_TABS;
        }
        // Ctrl+Left/Right turn the page from anywhere, the branch-prefix
        // input included — it has no use for them, and checking first means
        // it never sees them.
        if key.modifiers.contains(KeyModifiers::CONTROL)
            && matches!(key.code, KeyCode::Left | KeyCode::Right)
        {
            self.select_tab(self.tab.step(key.code == KeyCode::Right));
            return ModalOutcome::None;
        }
        if self.focus == Self::FOCUS_PREFIX && edit_input(&mut self.branch_prefix, key) {
            return ModalOutcome::None;
        }

        match (self.focus, key.code) {
            (Self::FOCUS_TABS, KeyCode::Left | KeyCode::Right) => {
                self.select_tab(self.tab.step(key.code == KeyCode::Right));
                return ModalOutcome::None;
            }
            (Self::FOCUS_EDITOR, KeyCode::Left) => {
                self.editor_index = wrap_dec(self.editor_index, EDITORS.len());
                return ModalOutcome::None;
            }
            (Self::FOCUS_EDITOR, KeyCode::Right) => {
                self.editor_index = (self.editor_index + 1) % EDITORS.len();
                return ModalOutcome::None;
            }
            // Auto → On → Off, and back the other way.
            (Self::FOCUS_PROGRESS, KeyCode::Right) => {
                self.agent_terminal_progress = match self.agent_terminal_progress {
                    None => Some(true),
                    Some(true) => Some(false),
                    Some(false) => None,
                };
                return ModalOutcome::None;
            }
            (Self::FOCUS_PROGRESS, KeyCode::Left) => {
                self.agent_terminal_progress = match self.agent_terminal_progress {
                    None => Some(false),
                    Some(false) => Some(true),
                    Some(true) => None,
                };
                return ModalOutcome::None;
            }
            (Self::FOCUS_TAB_POSITION, KeyCode::Left | KeyCode::Right) => {
                self.tab_icon_position = self.tab_icon_position.step(key.code == KeyCode::Right);
                return ModalOutcome::None;
            }
            _ => {}
        }

        let ring = self.ring();
        let mut position = ring.iter().position(|i| *i == self.focus).unwrap_or(0);
        if cycle_focus(&mut position, ring.len(), key) {
            self.focus = ring[position];
            return ModalOutcome::None;
        }

        match (self.focus, key.code) {
            // Into the page, rather than saving from the tab bar.
            (Self::FOCUS_TABS, KeyCode::Enter) => {
                if self.page_reachable() {
                    self.focus = self.tab.controls()[0];
                }
                ModalOutcome::None
            }
            // Enter toggles rather than saves: it is what a click sends, and a
            // click on a checkbox that closed the dialog would be a surprise.
            (Self::FOCUS_REMOTE_CONTROL, KeyCode::Enter | KeyCode::Char(' ')) => {
                self.remote_control = !self.remote_control;
                ModalOutcome::None
            }
            (Self::FOCUS_HOSTNAME, KeyCode::Enter | KeyCode::Char(' ')) => {
                self.title_hostname = !self.title_hostname;
                ModalOutcome::None
            }
            (Self::FOCUS_TAB_DIM, KeyCode::Enter | KeyCode::Char(' ')) => {
                self.tab_tag_dim = !self.tab_tag_dim;
                ModalOutcome::None
            }
            (Self::FOCUS_TAB_POSITION, KeyCode::Enter | KeyCode::Char(' ')) => {
                self.tab_icon_position = self.tab_icon_position.step(true);
                ModalOutcome::None
            }
            (Self::FOCUS_TAB_SEPARATOR, KeyCode::Enter) => {
                ModalOutcome::Push(Box::new(Modal::TabPicker(Box::new(TabPickerModal::new(
                    TabPickerKind::Separator,
                    self,
                )))))
            }
            (Self::FOCUS_TAB_COLOUR, KeyCode::Enter) => ModalOutcome::Push(Box::new(
                Modal::TabPicker(Box::new(TabPickerModal::new(TabPickerKind::Colour, self))),
            )),
            (Self::FOCUS_SPINNER, KeyCode::Enter) => {
                ModalOutcome::Push(Box::new(Modal::AgentPicker(AgentPickerModal::styles(
                    self.agent_spinner,
                    self.agent_spinner_ms,
                ))))
            }
            (Self::FOCUS_SPEED, KeyCode::Enter) => {
                ModalOutcome::Push(Box::new(Modal::AgentPicker(AgentPickerModal::speeds(
                    self.agent_spinner,
                    self.agent_spinner_ms,
                ))))
            }
            (Self::FOCUS_THEME, KeyCode::Enter) => {
                ModalOutcome::Push(Box::new(Modal::ThemePicker(ThemePickerModal::new())))
            }
            (Self::FOCUS_INTEGRATION, KeyCode::Enter) => ModalOutcome::Push(Box::new(
                Modal::ClaudeIntegration(ClaudeIntegrationModal::new()),
            )),
            (Self::FOCUS_MANAGE, KeyCode::Enter) => ModalOutcome::Push(Box::new(
                Modal::CustomButtons(CustomButtonsModal::new(self.custom_buttons.clone())),
            )),
            (Self::FOCUS_CANCEL, KeyCode::Enter) => self.close_without_saving(),
            (_, KeyCode::Enter) => {
                ModalOutcome::Submit(ModalResult::SettingsSaved(Box::new(self.to_settings())))
            }
            _ => ModalOutcome::None,
        }
    }
}

// ------------------------------------------------------------- Agent pickers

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

    fn handle_key(&mut self, key: KeyEvent) -> ModalOutcome {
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

// ------------------------------------------------------------- Tab pickers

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

    fn handle_key(&mut self, key: KeyEvent) -> ModalOutcome {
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

// ------------------------------------------------------------------ Theme picker

/// Scrollable list over [`crate::theme::THEMES`]. Moving the highlight applies
/// the candidate theme to the whole app immediately — the panes behind the
/// dialog are the preview — and Esc puts back what was active when the picker
/// opened. Enter commits the slug to the Settings dialog underneath, which
/// still has to be saved to persist it.
#[derive(Debug)]
pub struct ThemePickerModal {
    /// Highlighted row, an index into [`crate::theme::THEMES`].
    pub index: usize,
    /// Active slug when the picker opened, restored on Esc.
    opened_with: &'static str,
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

    fn handle_key(&mut self, key: KeyEvent) -> ModalOutcome {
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

fn wrap_dec(index: usize, len: usize) -> usize {
    if index == 0 { len - 1 } else { index - 1 }
}

// ---------------------------------------------------------------- Custom buttons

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

    fn apply_edit(&mut self, button: CustomClaudeButton) {
        match self.editing.take() {
            Some(index) if index < self.buttons.len() => self.buttons[index] = button,
            _ => self.buttons.push(button),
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

    fn handle_key(&mut self, key: KeyEvent) -> ModalOutcome {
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

// ------------------------------------------------------------------- Edit button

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
    /// The focus ring, in the order `ui/modals.rs` draws it.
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

    fn handle_key(&mut self, key: KeyEvent) -> ModalOutcome {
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

// --------------------------------------------------------------- Rename session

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
    /// The focus ring, in the order `ui/modals.rs` draws it.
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

    fn handle_key(&mut self, key: KeyEvent) -> ModalOutcome {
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

// ----------------------------------------------------------------------- Confirm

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

    fn handle_key(&mut self, key: KeyEvent) -> ModalOutcome {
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
    use ratatui::crossterm::event::{KeyEventKind, KeyModifiers};

    fn key(code: KeyCode) -> KeyEvent {
        KeyEvent {
            code,
            modifiers: KeyModifiers::NONE,
            kind: KeyEventKind::Press,
            state: ratatui::crossterm::event::KeyEventState::NONE,
        }
    }

    fn ctrl(code: KeyCode) -> KeyEvent {
        KeyEvent {
            modifiers: KeyModifiers::CONTROL,
            ..key(code)
        }
    }

    fn typed(text: &str) -> Vec<KeyEvent> {
        text.chars().map(|c| key(KeyCode::Char(c))).collect()
    }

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

    #[test]
    fn add_modal_decides_the_kind_from_the_path() {
        let dir = tempfile::tempdir().unwrap();
        let mut modal = AddRepositoryModal::new();
        modal
            .path
            .set_value(dir.path().to_string_lossy().to_string());
        // A plain folder is a workspace, named after itself.
        let status = modal.evaluate();
        assert_eq!(status.message, "Adds a Workspace");
        assert_eq!(status.kind, Some(AddKind::Workspace));
        assert!(status.valid);
        let folder = dir
            .path()
            .file_name()
            .unwrap()
            .to_string_lossy()
            .to_string();
        match modal.handle_key(key(KeyCode::Enter)) {
            ModalOutcome::Submit(ModalResult::WorkspaceAdded { name, .. }) => {
                assert_eq!(name, folder)
            }
            other => panic!("expected a workspace, got {other:?}"),
        }

        // With `.git` it can only be a repository (issue #74 D8).
        std::fs::create_dir(dir.path().join(".git")).unwrap();
        let status = modal.evaluate();
        assert_eq!(status.kind, Some(AddKind::Repository));
        assert_eq!(status.message, format!("Adds a Repository: {folder}"));
        assert!(matches!(
            modal.handle_key(key(KeyCode::Enter)),
            ModalOutcome::Submit(ModalResult::RepositoryAdded { .. })
        ));

        // A subfolder of a repository without its own `.git` is a workspace.
        std::fs::create_dir(dir.path().join("services")).unwrap();
        modal
            .path
            .set_value(dir.path().join("services").to_string_lossy().to_string());
        assert_eq!(modal.evaluate().kind, Some(AddKind::Workspace));
    }

    #[test]
    fn add_modal_path_messages_in_order() {
        let dir = tempfile::tempdir().unwrap();
        let mut modal = AddRepositoryModal::new();
        assert_eq!(modal.evaluate().message, "");
        modal
            .path
            .set_value(dir.path().join("nope").to_string_lossy().to_string());
        assert_eq!(modal.evaluate().message, "Path does not exist");
        std::fs::write(dir.path().join("file"), "x").unwrap();
        modal
            .path
            .set_value(dir.path().join("file").to_string_lossy().to_string());
        assert_eq!(modal.evaluate().message, "Path is not a directory");
    }

    /// A bare repository is git's admin folder: neither a repository
    /// forestui can open nor a place to run agents in.
    #[test]
    fn add_modal_refuses_a_bare_repository() {
        let dir = tempfile::tempdir().unwrap();
        for sub in ["objects", "refs"] {
            std::fs::create_dir(dir.path().join(sub)).unwrap();
        }
        std::fs::write(dir.path().join("HEAD"), "ref: refs/heads/main\n").unwrap();
        let mut modal = AddRepositoryModal::new();
        modal
            .path
            .set_value(dir.path().to_string_lossy().to_string());
        let status = modal.evaluate();
        assert!(!status.valid);
        assert!(
            status.message.starts_with("A bare git repository"),
            "{}",
            status.message
        );
    }

    /// Issue #74 R4: a repository directly inside a tracked workspace is
    /// already in its tree; one nested deeper is not, and may be added.
    #[test]
    fn add_modal_refuses_a_repository_a_workspace_holds() {
        let dir = tempfile::tempdir().unwrap();
        let root = std::fs::canonicalize(dir.path()).unwrap().join("acme");
        for repo in ["api/.git", "services/billing/.git"] {
            std::fs::create_dir_all(root.join(repo)).unwrap();
        }
        let mut modal = AddRepositoryModal::new();
        modal.workspace_folders.push((root.clone(), "acme".into()));
        modal
            .path
            .set_value(root.join("api").to_string_lossy().to_string());
        let status = modal.evaluate();
        assert!(!status.valid);
        assert_eq!(status.message, "Part of workspace 'acme'");

        modal
            .path
            .set_value(root.join("services/billing").to_string_lossy().to_string());
        let status = modal.evaluate();
        assert!(status.valid, "{}", status.message);
        assert_eq!(status.message, "Adds a Repository: billing");
    }

    #[test]
    fn add_modal_refuses_tracked_paths_however_spelled() {
        let dir = tempfile::tempdir().unwrap();
        let real = dir.path().join("acme");
        std::fs::create_dir(&real).unwrap();
        let link = dir.path().join("link");
        std::os::unix::fs::symlink(&real, &link).unwrap();
        let mut modal = AddRepositoryModal::new();
        modal.tracked.push(TrackedEntry {
            resolved: crate::state::resolve(&real.to_string_lossy()),
            kind: "workspace",
            name: "acme".into(),
        });
        for spelling in [
            real.to_string_lossy().to_string(),
            format!("{}/", real.to_string_lossy()),
            link.to_string_lossy().to_string(),
        ] {
            modal.path.set_value(spelling.clone());
            let status = modal.evaluate();
            assert_eq!(
                status.message, "Already tracked as workspace 'acme'",
                "{spelling}"
            );
            assert!(!status.valid);
        }
    }

    #[test]
    fn add_modal_checks_the_workspace_name() {
        let dir = tempfile::tempdir().unwrap();
        let mut modal = AddRepositoryModal::new();
        modal.names.push(("demo".into(), "repository"));
        modal.names.push(("gone".into(), "workspace"));
        modal
            .path
            .set_value(dir.path().to_string_lossy().to_string());
        let mut name = |value: &str| {
            modal.name_edited = true;
            modal.name.set_value(value);
            modal.evaluate().message
        };
        assert_eq!(name("   "), "Name cannot be empty");
        assert_eq!(name(&"x".repeat(41)), "Name too long (max 40 characters)");
        assert_eq!(name("a\u{7}b"), "Name cannot contain control characters");
        assert_eq!(name("demo"), "Name already in use by repository 'demo'");
        // A hidden workspace still holds its name.
        assert_eq!(name("gone"), "Name already in use by workspace 'gone'");
        assert_eq!(name("api:auth"), "Name cannot contain ':' or '/'");
        assert_eq!(name("a/b"), "Name cannot contain ':' or '/'");
        // The name is a folder too (`<forest>/<name>/<repo>/…`).
        assert_eq!(name(".."), "Name cannot be '.' or '..'");
        assert_eq!(name("."), "Name cannot be '.' or '..'");
        assert_eq!(name("acme"), "Adds a Workspace");
    }

    #[test]
    fn the_workspace_name_follows_the_path_until_edited() {
        let dir = tempfile::tempdir().unwrap();
        let base = dir.path().to_string_lossy().to_string();
        std::fs::create_dir(dir.path().join("acme")).unwrap();
        std::fs::create_dir(dir.path().join("other")).unwrap();
        let mut modal = AddRepositoryModal::new();
        for event in typed(&format!("{base}/acme")) {
            modal.handle_key(event);
        }
        assert_eq!(modal.name.value(), "acme");
        // Tab reaches the Name field, which is shown for a workspace.
        modal.handle_key(key(KeyCode::Tab));
        assert_eq!(modal.focus, AddRepositoryModal::FOCUS_NAME);
        for event in typed("-x") {
            modal.handle_key(event);
        }
        assert_eq!(modal.effective_name(), "acme-x");
        // Back on the path, the edited name stays the user's.
        modal.handle_key(key(KeyCode::BackTab));
        modal.path.set_value(format!("{base}/other"));
        assert_eq!(modal.effective_name(), "acme-x");
    }

    /// The Name field can disappear under the focus (the folder became a
    /// repository): keys then go to the path, never to a hidden field.
    #[test]
    fn focus_leaves_a_name_field_that_disappeared() {
        let dir = tempfile::tempdir().unwrap();
        let mut modal = AddRepositoryModal::new();
        modal
            .path
            .set_value(dir.path().to_string_lossy().to_string());
        modal.focus = AddRepositoryModal::FOCUS_NAME;
        std::fs::create_dir(dir.path().join(".git")).unwrap();
        modal.handle_key(key(KeyCode::Char('x')));
        assert_eq!(modal.focus, AddRepositoryModal::FOCUS_PATH);
        assert!(modal.path.value().ends_with('x'), "typed into the path");
        assert!(!modal.name_edited, "the key did not go to the hidden field");
    }

    #[test]
    fn the_name_field_is_skipped_for_a_repository() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::create_dir(dir.path().join(".git")).unwrap();
        let mut modal = AddRepositoryModal::new();
        modal
            .path
            .set_value(dir.path().to_string_lossy().to_string());
        modal.handle_key(key(KeyCode::Tab));
        assert_eq!(modal.focus, AddRepositoryModal::FOCUS_ADD);
        assert!(!Modal::AddRepository(modal).set_focus(AddRepositoryModal::FOCUS_NAME));
    }

    #[test]
    fn add_worktree_autofills_branch_from_name() {
        let repo = Repository::new("demo".into(), "/tmp/demo".into());
        let mut modal = AddWorktreeModal::new(
            &repo,
            vec!["main".into()],
            vec![],
            PathBuf::from("/forest"),
            "feat/".into(),
        );
        for k in typed("my feature!") {
            modal.handle_key(k);
        }
        assert_eq!(modal.sanitized_name(), "myfeature");
        assert_eq!(modal.branch.value(), "feat/myfeature");
        assert_eq!(
            modal.path_preview().unwrap(),
            PathBuf::from("/forest/demo/myfeature")
        );
    }

    #[test]
    fn add_worktree_rejects_unknown_existing_branch() {
        let repo = Repository::new("demo".into(), "/tmp/demo".into());
        let mut modal = AddWorktreeModal::new(
            &repo,
            vec!["main".into()],
            vec![],
            PathBuf::from("/forest"),
            "feat/".into(),
        );
        modal.name.set_value("wt");
        modal.new_branch = false;
        modal.search.set_value("nope");
        assert!(!modal.can_create());
        modal.focus = modal.create_index();
        modal.handle_key(key(KeyCode::Enter));
        assert!(modal.error.contains("does not exist"));

        modal.search.set_value("main");
        assert!(modal.can_create());
        assert!(matches!(
            modal.handle_key(key(KeyCode::Enter)),
            ModalOutcome::Submit(ModalResult::WorktreeCreated { .. })
        ));
    }

    /// Clicking a branch row has to *pick* the branch, not just light it up:
    /// `can_create` reads `search`, so a mouse-only user was left with Create
    /// permanently disabled and no way to choose.
    #[test]
    fn clicking_a_branch_row_selects_that_branch() {
        let repo = Repository::new("demo".into(), "/tmp/demo".into());
        let mut modal = Modal::AddWorktree(Box::new(AddWorktreeModal::new(
            &repo,
            vec!["main".into(), "feat/login".into()],
            vec![],
            PathBuf::from("/forest"),
            "feat/".into(),
        )));
        let expected = if let Modal::AddWorktree(m) = &mut modal {
            m.name.set_value("wt");
            m.new_branch = false;
            assert!(!m.can_create(), "nothing is picked yet");
            m.matches()[1].0.clone()
        } else {
            panic!("add worktree modal expected")
        };

        modal.set_row(1);

        let Modal::AddWorktree(m) = &modal else {
            panic!("add worktree modal expected")
        };
        assert_eq!(m.selected_branch(), expected);
        assert!(m.can_create(), "the clicked branch was never committed");
    }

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

    /// Settings with no control in the dialog ride through it: saving the
    /// dialog must not reset the sidebar width or undo an uninstall's
    /// opt-out (issue #76).
    #[test]
    fn saving_the_dialog_keeps_settings_it_has_no_control_for() {
        let settings = Settings {
            sidebar_width: 50,
            claude_plugin_opted_out: true,
            ..Settings::default()
        };
        let back = SettingsModal::new(&settings).to_settings();
        assert_eq!(back.sidebar_width, 50);
        assert!(back.claude_plugin_opted_out);
    }

    #[test]
    fn settings_cycles_selects_and_saves() {
        let mut modal = SettingsModal::new(&Settings::default());
        modal.focus = SettingsModal::FOCUS_EDITOR;
        let start = modal.editor_index;
        modal.handle_key(key(KeyCode::Right));
        assert_ne!(modal.editor_index, start);
        modal.handle_key(key(KeyCode::Left));
        assert_eq!(modal.editor_index, start);

        modal.focus = SettingsModal::FOCUS_SAVE;
        match modal.handle_key(key(KeyCode::Enter)) {
            ModalOutcome::Submit(ModalResult::SettingsSaved(s)) => {
                assert_eq!(s.default_editor, EDITORS[modal.editor_index].1);
            }
            other => panic!("unexpected outcome: {other:?}"),
        }
    }

    /// The dialog opens on General with the tab bar focused; Left/Right there
    /// turn the page (wrapping), and Tab walks only the page on show.
    #[test]
    fn settings_tabs_turn_and_each_page_has_its_own_ring() {
        let mut modal = SettingsModal::new(&Settings::default());
        assert_eq!(modal.tab, SettingsTab::General);
        assert_eq!(modal.focus, SettingsModal::FOCUS_TABS);

        modal.handle_key(key(KeyCode::Right));
        assert_eq!(modal.tab, SettingsTab::Appearance);
        modal.handle_key(key(KeyCode::Left));
        modal.handle_key(key(KeyCode::Left));
        assert_eq!(modal.tab, SettingsTab::Terminal, "Left wraps");

        for tab in SettingsTab::ALL {
            modal.select_tab(tab);
            let mut seen = vec![modal.focus];
            for _ in 0..modal.ring().len() - 1 {
                modal.handle_key(key(KeyCode::Tab));
                seen.push(modal.focus);
            }
            let mut expected = vec![SettingsModal::FOCUS_TABS];
            expected.extend(tab.controls());
            expected.extend([SettingsModal::FOCUS_SAVE, SettingsModal::FOCUS_CANCEL]);
            assert_eq!(seen, expected, "{tab:?}");
            modal.handle_key(key(KeyCode::Tab));
            assert_eq!(modal.focus, SettingsModal::FOCUS_TABS, "{tab:?} wraps");
            modal.handle_key(key(KeyCode::BackTab));
            assert_eq!(modal.focus, SettingsModal::FOCUS_CANCEL, "{tab:?} back");
        }

        // Enter on the tab bar goes into the page; it does not save.
        modal.select_tab(SettingsTab::Claude);
        assert!(matches!(
            modal.handle_key(key(KeyCode::Enter)),
            ModalOutcome::None
        ));
        assert_eq!(modal.focus, SettingsModal::FOCUS_INTEGRATION);

        // A click on a control of another page does not move the focus there.
        modal.focus_control(SettingsModal::FOCUS_EDITOR);
        assert_eq!(modal.focus, SettingsModal::FOCUS_INTEGRATION);
    }

    /// Ctrl+Left/Right turn the page from anywhere, the branch-prefix input
    /// included, without touching the text in it.
    #[test]
    fn settings_ctrl_arrows_turn_the_page_from_the_prefix_input() {
        let mut modal = SettingsModal::new(&Settings::default());
        modal.focus = SettingsModal::FOCUS_PREFIX;
        let before = modal.branch_prefix.value().to_string();
        assert!(matches!(
            modal.handle_key(ctrl(KeyCode::Right)),
            ModalOutcome::None
        ));
        assert_eq!(modal.tab, SettingsTab::Appearance);
        assert_eq!(modal.focus, SettingsModal::FOCUS_TABS);
        assert_eq!(modal.branch_prefix.value(), before);
        modal.handle_key(ctrl(KeyCode::Left));
        modal.handle_key(ctrl(KeyCode::Left));
        assert_eq!(modal.tab, SettingsTab::Terminal);

        // Through the whole Modal, which filters modified keys first.
        let mut wrapped = Modal::Settings(Box::new(SettingsModal::new(&Settings::default())));
        wrapped.handle_key(ctrl(KeyCode::Right));
        let Modal::Settings(m) = &wrapped else {
            unreachable!()
        };
        assert_eq!(m.tab, SettingsTab::Appearance);
    }

    /// The settings a dialog's key saved.
    fn saved(outcome: ModalOutcome) -> Settings {
        match outcome {
            ModalOutcome::Submit(ModalResult::SettingsSaved(settings)) => *settings,
            other => panic!("not saved: {other:?}"),
        }
    }

    /// The tab-look controls: the checkbox toggles, the position cycles both
    /// ways and on Enter, the pickers open, and Save carries all of it.
    #[test]
    fn settings_tab_controls_edit_and_save() {
        let mut modal = SettingsModal::new(&Settings::default());
        modal.select_tab(SettingsTab::Appearance);
        modal.focus = SettingsModal::FOCUS_TAB_DIM;
        modal.handle_key(key(KeyCode::Char(' ')));
        assert!(!modal.tab_tag_dim);
        modal.focus = SettingsModal::FOCUS_TAB_POSITION;
        modal.handle_key(key(KeyCode::Right));
        assert_eq!(modal.tab_icon_position.slug(), "end");
        modal.handle_key(key(KeyCode::Enter));
        assert_eq!(modal.tab_icon_position.slug(), "start");
        modal.handle_key(key(KeyCode::Left));
        assert_eq!(modal.tab_icon_position.slug(), "end");
        modal.focus = SettingsModal::FOCUS_TAB_SEPARATOR;
        assert!(matches!(
            modal.handle_key(key(KeyCode::Enter)),
            ModalOutcome::Push(m) if matches!(*m, Modal::TabPicker(ref p) if p.kind == TabPickerKind::Separator)
        ));
        modal.focus = SettingsModal::FOCUS_TAB_COLOUR;
        assert!(matches!(
            modal.handle_key(key(KeyCode::Enter)),
            ModalOutcome::Push(m) if matches!(*m, Modal::TabPicker(ref p) if p.kind == TabPickerKind::Colour)
        ));
        modal.focus = SettingsModal::FOCUS_SAVE;
        let settings = saved(modal.handle_key(key(KeyCode::Enter)));
        assert!(!settings.tab_tag_dim);
        assert_eq!(settings.tab_icon_position, "end");
        assert_eq!(settings.tab_separator, "|");
        assert_eq!(settings.tab_separator_colour, "colour75");
    }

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

    /// Edits on one page survive turning to another, and Save carries every
    /// page; the hostname checkbox toggles like Remote Control does.
    #[test]
    fn settings_edits_survive_tab_switches_and_save_together() {
        let mut modal = SettingsModal::new(&Settings::default());
        assert!(modal.title_hostname, "on unless the user turns it off");
        // General: the editor.
        modal.focus = SettingsModal::FOCUS_EDITOR;
        modal.handle_key(key(KeyCode::Right));
        let editor = EDITORS[modal.editor_index].1;
        // Terminal: hostname off, ring On.
        modal.select_tab(SettingsTab::Terminal);
        modal.focus = SettingsModal::FOCUS_HOSTNAME;
        modal.handle_key(key(KeyCode::Char(' ')));
        assert!(!modal.title_hostname);
        assert!(matches!(
            modal.handle_key(key(KeyCode::Enter)),
            ModalOutcome::None
        ));
        assert!(modal.title_hostname, "Enter toggles, it does not submit");
        modal.handle_key(key(KeyCode::Enter));
        modal.focus = SettingsModal::FOCUS_PROGRESS;
        modal.handle_key(key(KeyCode::Right));
        // Claude: Remote Control off.
        modal.select_tab(SettingsTab::Claude);
        modal.focus = SettingsModal::FOCUS_REMOTE_CONTROL;
        modal.handle_key(key(KeyCode::Enter));
        // Back to General: the editor change is still there.
        modal.select_tab(SettingsTab::General);
        assert_eq!(EDITORS[modal.editor_index].1, editor);

        modal.focus = SettingsModal::FOCUS_SAVE;
        let ModalOutcome::Submit(ModalResult::SettingsSaved(saved)) =
            modal.handle_key(key(KeyCode::Enter))
        else {
            panic!("Save must submit the settings");
        };
        assert_eq!(saved.default_editor, editor);
        assert!(!saved.title_hostname);
        assert_eq!(saved.agent_terminal_progress, Some(true));
        assert!(!saved.remote_control);
        let reopened = SettingsModal::new(&saved);
        assert!(!reopened.title_hostname, "the dialog shows what was stored");
    }

    /// With no room for any section, the page's controls leave the focus
    /// ring, and a control focused before the terminal shrank gives the key
    /// to the tab bar instead of taking it unseen.
    #[test]
    fn settings_an_unseen_page_takes_no_keys() {
        let mut modal = SettingsModal::new(&Settings::default());
        modal.focus = SettingsModal::FOCUS_PREFIX;
        let before = modal.branch_prefix.value().to_string();
        modal.page_rows.set(SettingsModal::MIN_PAGE_ROWS - 1);
        assert_eq!(
            modal.ring(),
            vec![
                SettingsModal::FOCUS_TABS,
                SettingsModal::FOCUS_SAVE,
                SettingsModal::FOCUS_CANCEL
            ]
        );
        modal.handle_key(key(KeyCode::Char('x')));
        assert_eq!(
            modal.branch_prefix.value(),
            before,
            "typed into an unseen input"
        );
        assert_eq!(modal.focus, SettingsModal::FOCUS_TABS);
        // Enter on the tab bar has nowhere to go.
        assert!(matches!(
            modal.handle_key(key(KeyCode::Enter)),
            ModalOutcome::None
        ));
        assert_eq!(modal.focus, SettingsModal::FOCUS_TABS);
        modal.handle_key(key(KeyCode::Tab));
        assert_eq!(modal.focus, SettingsModal::FOCUS_SAVE);
        // A click on a page control is refused too.
        assert!(!modal.focus_control(SettingsModal::FOCUS_EDITOR));

        // Room again: the page is back in the ring.
        modal.page_rows.set(SettingsModal::MIN_PAGE_ROWS);
        assert!(modal.focus_control(SettingsModal::FOCUS_PREFIX));
    }

    /// Only the Appearance page animates, so only it asks for repaints.
    #[test]
    fn settings_ticks_only_where_the_spinner_shows() {
        let mut modal = Modal::Settings(Box::new(SettingsModal::new(&Settings::default())));
        assert!(!modal.tick(), "General holds still");
        if let Modal::Settings(m) = &mut modal {
            m.select_tab(SettingsTab::Appearance);
        }
        assert!(modal.tick());
    }

    /// A click on a control of a page no longer on show is refused, and says
    /// so, so the click does not go on to act on whatever has the focus.
    #[test]
    fn settings_refuses_focus_on_another_pages_control() {
        let mut modal = Modal::Settings(Box::new(SettingsModal::new(&Settings::default())));
        assert!(!modal.set_focus(SettingsModal::FOCUS_PROGRESS));
        assert!(modal.set_focus(SettingsModal::FOCUS_EDITOR));
    }

    /// A click on a tab selects its page, through the same `set_row` path the
    /// mouse uses.
    #[test]
    fn settings_a_tab_click_selects_its_page() {
        let mut modal = Modal::Settings(Box::new(SettingsModal::new(&Settings::default())));
        modal.set_focus(SettingsModal::FOCUS_TABS);
        modal.set_row(SettingsTab::Terminal.index());
        let Modal::Settings(m) = &modal else {
            unreachable!()
        };
        assert_eq!(m.tab, SettingsTab::Terminal);
        assert_eq!(m.focus, SettingsModal::FOCUS_TABS);
    }

    /// The Remote Control checkbox opens showing the stored value, toggles on
    /// Space and on Enter (a click sends Enter, and must not save and close),
    /// and Save carries whatever it shows.
    #[test]
    fn settings_toggles_and_saves_remote_control() {
        let mut modal = SettingsModal::new(&Settings::default());
        assert!(modal.remote_control, "on unless the user turns it off");

        modal.select_tab(SettingsTab::Claude);
        modal.focus = SettingsModal::FOCUS_REMOTE_CONTROL;
        assert!(matches!(
            modal.handle_key(key(KeyCode::Char(' '))),
            ModalOutcome::None
        ));
        assert!(!modal.remote_control);
        assert!(matches!(
            modal.handle_key(key(KeyCode::Enter)),
            ModalOutcome::None
        ));
        assert!(modal.remote_control, "Enter toggles, it does not submit");
        modal.handle_key(key(KeyCode::Enter));

        modal.focus = SettingsModal::FOCUS_SAVE;
        let ModalOutcome::Submit(ModalResult::SettingsSaved(saved)) =
            modal.handle_key(key(KeyCode::Enter))
        else {
            panic!("Save must submit the settings");
        };
        assert!(!saved.remote_control);

        let reopened = SettingsModal::new(&saved);
        assert!(!reopened.remote_control, "the dialog shows what was stored");
    }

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

    #[test]
    fn base_branch_default_prefers_remote() {
        let branches = vec!["main".to_string(), "origin/main".to_string()];
        let remotes = vec!["origin".to_string()];
        assert_eq!(
            default_base_branch(&branches, &remotes, "main"),
            "origin/main"
        );
        assert_eq!(default_base_branch(&branches, &[], "main"), "main");
        assert_eq!(default_base_branch(&branches, &[], "nope"), "main");
        assert_eq!(default_base_branch(&[], &[], "main"), "");
    }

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

    /// A previewed theme must not outlive the dialog it was previewed in:
    /// closing Settings without saving restores the theme it opened with.
    #[test]
    fn cancelling_settings_abandons_a_previewed_theme() {
        let _guard = crate::theme::test_lock();
        crate::theme::set_active("forest-dark");

        let mut settings = SettingsModal::new(&Settings::default());
        // The picker previewed and committed a different slug into the dialog.
        crate::theme::set_active("dracula");
        settings.theme_slug = "dracula";

        assert!(matches!(
            settings.handle_key(key(KeyCode::Esc)),
            ModalOutcome::Close
        ));
        assert_eq!(crate::theme::active().slug, "forest-dark");
    }

    #[test]
    fn saving_settings_carries_the_chosen_theme() {
        let _guard = crate::theme::test_lock();
        let mut settings = SettingsModal::new(&Settings::default());
        settings.theme_slug = "nord";
        settings.focus = SettingsModal::FOCUS_SAVE;

        let ModalOutcome::Submit(ModalResult::SettingsSaved(saved)) =
            settings.handle_key(key(KeyCode::Enter))
        else {
            panic!("Save must submit the settings");
        };
        assert_eq!(saved.theme_name, "nord");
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
