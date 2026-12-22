//! The dialog that creates a worktree from a GitHub issue.

use super::{cycle_focus, edit_input, is_escape};
use crate::modal::{ModalEffect, ModalOutcome, ModalResult};
use crate::models::{GitHubIssue, Repository};
use crate::ui::widgets::TextInput;
use crate::util;
use ratatui::crossterm::event::{KeyCode, KeyEvent};
use std::path::PathBuf;
use uuid::Uuid;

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
    /// The focus ring, in the order `ui/modals/create_from_issue.rs` draws it.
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

    pub(super) fn handle_key(&mut self, key: KeyEvent) -> ModalOutcome {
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

#[cfg(test)]
mod tests {
    use super::*;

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
}
