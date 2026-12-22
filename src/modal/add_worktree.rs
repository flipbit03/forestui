//! The Add Worktree dialog.

use super::{cycle_focus, edit_input, is_escape};
use crate::modal::{ModalOutcome, ModalResult};
use crate::models::Repository;
use crate::ui::widgets::TextInput;
use crate::util;
use ratatui::crossterm::event::{KeyCode, KeyEvent};
use std::path::PathBuf;
use uuid::Uuid;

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

    pub(super) fn handle_key(&mut self, key: KeyEvent) -> ModalOutcome {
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

#[cfg(test)]
mod tests {
    use super::*;
    use crate::modal::Modal;
    use crate::modal::test_support::{key, typed};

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
}
