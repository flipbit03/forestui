//! The sidebar's rows and its cursor.

use super::App;
use uuid::Uuid;

/// The branch to show beside a worktree name, or `None` when it only repeats it.
///
/// `w` creates `<branch_prefix><name>`, which is the overwhelmingly common case,
/// so showing it back costs a third of the sidebar and tells the user nothing. A
/// branch that genuinely differs — an existing branch checked out under another
/// name — is worth the space.
fn informative_branch(branch: &str, name: &str, prefix: &str) -> Option<String> {
    if branch == name || branch == format!("{prefix}{name}") {
        return None;
    }
    Some(branch.to_string())
}

/// One visible line in the sidebar tree.
#[derive(Debug, Clone)]
pub enum SidebarRow {
    Repository {
        id: Uuid,
        name: String,
        /// Whether the row has anything to fold away, so a leaf repository does
        /// not grow a twisty that would do nothing.
        has_worktrees: bool,
        collapsed: bool,
        /// 0 at the top level, 1 inside a workspace (issue #74 R1).
        depth: u8,
    },
    Worktree {
        repo_id: Uuid,
        id: Uuid,
        name: String,
        /// The branch, when it says something the name does not. A worktree
        /// created here is `<branch_prefix><name>`, so printing that beside the
        /// name is pure repetition — and in a 35-column sidebar the repetition
        /// is what gets truncated, leaving every row ending in `[feat/doc-impro`.
        branch: Option<String>,
        is_last: bool,
        /// Its repository's depth: 0 at the top level, 1 inside a workspace.
        depth: u8,
    },
    /// A tracked plain folder (issue #74). Folds open onto the repositories
    /// directly inside it (R1).
    Workspace {
        id: Uuid,
        name: String,
        has_repositories: bool,
        collapsed: bool,
    },
    ArchivedHeader,
    ArchivedWorktree {
        repo_id: Uuid,
        id: Uuid,
        name: String,
        repo_name: String,
    },
}

impl SidebarRow {
    /// What selecting this row selects; `None` for a header.
    pub fn selection(&self) -> Option<crate::models::Selection> {
        use crate::models::Selection;
        match self {
            SidebarRow::Repository { id, .. } => Some(Selection::Repository(*id)),
            SidebarRow::Worktree { repo_id, id, .. }
            | SidebarRow::ArchivedWorktree { repo_id, id, .. } => Some(Selection::Worktree {
                repo: *repo_id,
                worktree: *id,
            }),
            SidebarRow::Workspace { id, .. } => Some(Selection::Workspace(*id)),
            SidebarRow::ArchivedHeader => None,
        }
    }
}

impl App {
    pub fn rebuild_rows(&mut self) {
        let mut rows = Vec::new();
        let top: Vec<&crate::models::Repository> = self.state.top_level_repositories().collect();
        for repo in top {
            self.push_repository_rows(&mut rows, repo, 0);
        }

        // Workspaces follow every top-level repository and its worktrees,
        // ahead of the archived section, each folding open onto the
        // repositories inside it (issue #74 R1); a workspace whose folder is
        // missing is hidden with its whole subtree.
        for workspace in self.state.visible_workspaces() {
            let repos = self.state.repositories_in(workspace.id);
            let collapsed = self.collapsed.contains(&workspace.id);
            rows.push(SidebarRow::Workspace {
                id: workspace.id,
                name: workspace.name.clone(),
                has_repositories: !repos.is_empty(),
                collapsed,
            });
            if collapsed {
                continue;
            }
            for repo in repos {
                self.push_repository_rows(&mut rows, repo, 1);
            }
        }

        if self.state.show_archived && self.state.has_archived_worktrees() {
            let header = rows.len();
            rows.push(SidebarRow::ArchivedHeader);
            for repo in self.state.repositories() {
                // A repository the tree hides (gone, or in a workspace whose
                // folder is gone) hides its archived worktrees too.
                let hidden = self.state.hidden_repositories.contains(&repo.id)
                    || self
                        .state
                        .workspace_of(repo)
                        .is_some_and(|w| self.state.hidden_workspaces.contains(&w.id));
                if hidden {
                    continue;
                }
                for worktree in repo.archived_worktrees() {
                    rows.push(SidebarRow::ArchivedWorktree {
                        repo_id: repo.id,
                        id: worktree.id,
                        name: worktree.name.clone(),
                        // `acme:api`, so two workspaces' `api` tell apart.
                        repo_name: self.state.repository_label(repo),
                    });
                }
            }
            // Every archived worktree hidden with its repository: no header
            // over an empty section.
            if rows.len() == header + 1 {
                rows.pop();
            }
        }

        self.rows = rows;
        if self.sidebar_index >= self.rows.len() {
            self.sidebar_index = self.rows.len().saturating_sub(1);
        }
        // A repository or worktree that came or went changes which row each
        // live session belongs to.
        if !self.live.sessions.is_empty() {
            self.agents_index_owners();
        }
    }

    /// A repository's row and, unless it is folded shut, its worktrees'.
    fn push_repository_rows(
        &self,
        rows: &mut Vec<SidebarRow>,
        repo: &crate::models::Repository,
        depth: u8,
    ) {
        let active = repo.active_worktrees();
        rows.push(SidebarRow::Repository {
            id: repo.id,
            name: repo.name.clone(),
            has_worktrees: !active.is_empty(),
            collapsed: self.collapsed.contains(&repo.id),
            depth,
        });
        if self.collapsed.contains(&repo.id) {
            return;
        }
        let last_index = active.len().saturating_sub(1);
        for (index, worktree) in active.iter().enumerate() {
            rows.push(SidebarRow::Worktree {
                repo_id: repo.id,
                id: worktree.id,
                name: worktree.name.clone(),
                branch: informative_branch(
                    &worktree.branch,
                    &worktree.name,
                    &self.settings.branch_prefix,
                ),
                is_last: index == last_index,
                depth,
            });
        }
    }

    /// Move the sidebar cursor onto whatever is currently selected.
    pub(super) fn sync_sidebar_index(&mut self) {
        let selection = self.state.selection;
        if let Some(index) = self
            .rows
            .iter()
            .position(|row| row.selection() == Some(selection))
        {
            self.sidebar_index = index;
        }
    }

    /// The selected worktree went into the archived section, or that section
    /// closed over it: its repository
    /// is selected instead, or the workspace that one is folded away in.
    /// Otherwise the pane would describe a row that is not there.
    pub(super) fn leave_hidden_row(&mut self) {
        use crate::models::Selection;
        let shown = |app: &Self, selection| {
            app.rows
                .iter()
                .any(|row| row.selection() == Some(selection))
        };
        if !self.state.selection.is_worktree() || shown(self, self.state.selection) {
            return;
        }
        let Some(repo) = self
            .state
            .selection
            .repository_id()
            .and_then(|id| self.state.find_repository(id))
        else {
            return;
        };
        let repo_id = repo.id;
        let workspace = self.state.workspace_of(repo).map(|w| w.id);
        match workspace {
            Some(id) if !shown(self, Selection::Repository(repo_id)) => {
                self.state.select_workspace(id)
            }
            _ => self.state.select_repository(repo_id),
        }
        self.refresh_sidebar_and_detail();
    }

    /// The rows changed: rebuild them and put the cursor back on the
    /// selection. The detail pane is left alone, its scroll with it.
    pub(super) fn refresh_sidebar(&mut self) {
        self.rebuild_rows();
        self.sync_sidebar_index();
    }

    /// The selection, or what the pane shows of it, changed along with the
    /// rows. The pane starts over from the top.
    pub(super) fn refresh_sidebar_and_detail(&mut self) {
        self.refresh_sidebar();
        self.reload_detail();
    }

    pub(super) fn move_sidebar(&mut self, delta: isize) {
        if self.rows.is_empty() {
            return;
        }
        let len = self.rows.len() as isize;
        let mut next = self.sidebar_index as isize + delta;
        next = next.clamp(0, len - 1);
        if next == self.sidebar_index as isize {
            return;
        }
        self.sidebar_index = next as usize;
        self.select_current_row();
    }

    /// Selecting follows the cursor: moving it loads the detail pane.
    pub(super) fn select_current_row(&mut self) {
        let Some(row) = self.rows.get(self.sidebar_index).cloned() else {
            return;
        };
        match row.selection() {
            Some(crate::models::Selection::Worktree { repo, worktree }) => {
                self.state.select_worktree(repo, worktree)
            }
            Some(crate::models::Selection::Repository(repo)) => self.state.select_repository(repo),
            Some(crate::models::Selection::Workspace(id)) => {
                self.state.select_workspace(id);
                self.reload_detail();
                self.scan_workspace(id);
                return;
            }
            _ => return,
        }
        self.reload_detail();
        // Landing on a repository (or one of its worktrees) is the moment its
        // tree should be fresh — an agent may have added one since last look.
        if let Some(repo_id) = self.state.selection.repository_id() {
            self.scan_worktrees(repo_id);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::app::test_support::{app_with_fixture, key};
    use ratatui::crossterm::event::KeyCode;

    #[tokio::test]
    async fn sidebar_lists_repository_then_active_worktrees() {
        let (_dir, mut app) = app_with_fixture();
        app.rebuild_rows();

        assert_eq!(app.rows.len(), 3, "one repo + two active worktrees");
        assert!(matches!(app.rows[0], SidebarRow::Repository { .. }));
        assert!(matches!(app.rows[1], SidebarRow::Worktree { .. }));

        // The archived section only appears once it is toggled on.
        app.handle_key(key(KeyCode::Char('A')));
        assert_eq!(app.rows.len(), 5, "plus the archived header and entry");
        assert!(matches!(app.rows[3], SidebarRow::ArchivedHeader));
        assert!(matches!(app.rows[4], SidebarRow::ArchivedWorktree { .. }));
    }

    /// The highlight and the pane name the same thing, whatever `A` hides.
    #[tokio::test]
    async fn hiding_the_archived_section_never_strands_the_pane() {
        let (_dir, mut app) = app_with_fixture();
        let highlighted = |app: &App| app.rows[app.sidebar_index].selection();
        app.handle_key(key(KeyCode::Char('A')));
        for _ in 0..5 {
            app.handle_key(key(KeyCode::Down));
        }
        assert!(matches!(
            app.rows[app.sidebar_index],
            SidebarRow::ArchivedWorktree { .. }
        ));
        app.handle_key(key(KeyCode::Char('A')));
        assert!(app.state.selection.is_repository());
        assert_eq!(highlighted(&app), Some(app.state.selection));

        // `h` hides a worktree the same way, unless its section is open.
        for open in [false, true] {
            if open {
                app.handle_key(key(KeyCode::Char('A')));
            }
            app.handle_key(key(KeyCode::Down));
            let selected = app.state.selection;
            assert!(selected.is_worktree());
            app.handle_key(key(KeyCode::Char('h')));
            assert_eq!(app.state.selection == selected, open);
            assert_eq!(highlighted(&app), Some(app.state.selection));
            if open {
                app.handle_key(key(KeyCode::Char('h')));
                app.handle_key(key(KeyCode::Char('A')));
            }
        }
        let (_dir, mut app) = app_with_fixture();

        // Anything else stays selected, through showing and hiding.
        app.handle_key(key(KeyCode::Down));
        let selected = app.state.selection;
        for _ in 0..2 {
            app.handle_key(key(KeyCode::Char('A')));
            assert_eq!(app.state.selection, selected);
            assert_eq!(highlighted(&app), Some(selected));
        }
    }

    #[tokio::test]
    async fn moving_the_sidebar_cursor_changes_the_selection() {
        let (_dir, mut app) = app_with_fixture();
        assert!(app.state.selection.is_repository());

        app.handle_key(key(KeyCode::Down));
        assert!(app.state.selection.is_worktree());
        assert_eq!(app.sidebar_index, 1);

        app.handle_key(key(KeyCode::Up));
        assert!(app.state.selection.is_repository());
    }

    /// The sidebar's branch column earns its space or does not appear.
    #[test]
    fn only_a_branch_that_differs_from_the_name_is_shown() {
        // What `w` creates: prefix + name, and so pure repetition.
        assert_eq!(informative_branch("feat/wt-a", "wt-a", "feat/"), None);
        // No prefix configured.
        assert_eq!(informative_branch("wt-a", "wt-a", ""), None);
        // An existing branch checked out under a different worktree name.
        assert_eq!(
            informative_branch("release-2", "hotfix", "feat/"),
            Some("release-2".to_string())
        );
        // Same name, different prefix — still worth showing.
        assert_eq!(
            informative_branch("bugfix/wt-a", "wt-a", "feat/"),
            Some("bugfix/wt-a".to_string())
        );
    }

    /// Folding a repository hides its worktrees without moving the selection.
    #[tokio::test]
    async fn collapsing_a_repository_hides_its_worktrees() {
        let (_dir, mut app) = app_with_fixture();
        let before = app.rows.len();
        assert!(
            app.rows
                .iter()
                .any(|row| matches!(row, SidebarRow::Worktree { .. })),
            "fixture has no worktree to fold away"
        );
        let selected = app.state.selection;

        app.toggle_collapsed(0);
        assert!(
            !app.rows
                .iter()
                .any(|row| matches!(row, SidebarRow::Worktree { .. }))
        );
        assert_eq!(
            app.state.selection, selected,
            "folding changed the selection"
        );

        app.toggle_collapsed(0);
        assert_eq!(app.rows.len(), before);
    }
}
