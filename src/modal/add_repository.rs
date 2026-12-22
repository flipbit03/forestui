//! The Add dialog behind `a`: a repository or a workspace, decided by the path.

use super::{cycle_focus, edit_input, is_escape};
use crate::modal::{ModalOutcome, ModalResult};
use crate::ui::widgets::TextInput;
use crate::util;
use ratatui::crossterm::event::{KeyCode, KeyEvent};
use std::path::PathBuf;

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
    /// The focus ring, in the order `ui/modals/add_repository.rs` draws it. These are the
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

    pub(super) fn handle_key(&mut self, key: KeyEvent) -> ModalOutcome {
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

#[cfg(test)]
mod tests {
    use super::*;
    use crate::modal::Modal;
    use crate::modal::test_support::{key, typed};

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
}
