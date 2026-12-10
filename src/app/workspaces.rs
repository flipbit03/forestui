//! Workspaces (issue #74): plain folders tracked for running agents in.
//!
//! A workspace is the Claude half of forestui on any directory — no git, no
//! worktrees, no issues. Everything here keeps the git code paths unaware of
//! it: a workspace is never handed to anything that takes a `Repository`.

use super::App;
use crate::event::{AppEvent, Severity};
use crate::models::{ClaudeSession, Selection, Workspace};
use std::path::Path;
use uuid::Uuid;

/// The direct children of `dir` that hold a git repository, sorted by name —
/// what "N repositories inside" counts and START IN offers. `None` when the
/// folder itself is missing. Blocking; run off the loop.
pub fn child_repositories(dir: &Path) -> Option<Vec<String>> {
    if !dir.is_dir() {
        return None;
    }
    let mut children: Vec<String> = std::fs::read_dir(dir)
        .map(|entries| {
            entries
                .flatten()
                .filter(|entry| {
                    let path = entry.path();
                    path.is_dir() && path.join(".git").exists()
                })
                .filter_map(|entry| entry.file_name().to_str().map(str::to_string))
                .collect()
        })
        .unwrap_or_default();
    children.sort();
    Some(children)
}

/// "No repositories inside", "1 repository inside", "N repositories inside".
pub fn count_line(count: usize) -> String {
    match count {
        0 => "No repositories inside".to_string(),
        1 => "1 repository inside".to_string(),
        n => format!("{n} repositories inside"),
    }
}

impl App {
    /// Track a new workspace and select it.
    pub(super) fn add_workspace(&mut self, path: String, name: String) {
        let workspace = Workspace::new(name.trim().to_string(), path);
        let id = workspace.id;
        self.state.add_workspace(workspace);
        self.report_save_error();
        self.state.select_workspace(id);
        self.rebuild_rows();
        self.sync_sidebar_index();
        self.reload_detail();
        self.scan_workspace(id);
        self.watch_sync();
    }

    /// Stop tracking a workspace. Its folder, sessions and any tmux windows
    /// open in it are left exactly as they are.
    pub(super) fn remove_workspace(&mut self, id: Uuid) {
        let name = self
            .state
            .find_workspace(id)
            .map(|w| w.name.clone())
            .unwrap_or_default();
        self.state.remove_workspace(id);
        self.workspace_children.remove(&id);
        self.start_in.remove(&id);
        self.report_save_error();
        self.rebuild_rows();
        self.select_after_row_vanished();
        self.watch_sync();
        self.notify(format!("Removed workspace '{name}'"), Severity::Information);
    }

    /// After the selected row went away, select whatever now sits under the
    /// cursor — or nothing, when the sidebar is empty.
    pub(super) fn select_after_row_vanished(&mut self) {
        let selected_row_exists = self
            .rows
            .iter()
            .any(|row| row.selection() == Some(self.state.selection));
        if selected_row_exists {
            self.sync_sidebar_index();
            return;
        }
        self.state.selection = Selection::None;
        if self.rows.get(self.sidebar_index).is_some() {
            self.select_current_row();
        } else {
            self.reload_detail();
        }
    }

    /// Check one workspace's folder in the background: whether it exists, and
    /// which of its direct children are repositories.
    pub(super) fn scan_workspace(&mut self, id: Uuid) {
        let Some(workspace) = self.state.find_workspace(id) else {
            return;
        };
        if !self.workspace_scans_in_flight.insert(id) {
            return;
        }
        let path = crate::util::expanduser(&workspace.path);
        let tx = self.tx.clone();
        tokio::spawn(async move {
            let children = tokio::task::spawn_blocking(move || child_repositories(&path))
                .await
                .ok()
                .flatten();
            tx.send(AppEvent::WorkspaceScanned { id, children });
        });
    }

    pub(super) fn scan_all_workspaces(&mut self) {
        let ids: Vec<Uuid> = self.state.workspaces().iter().map(|w| w.id).collect();
        for id in ids {
            self.scan_workspace(id);
        }
    }

    /// Fold a workspace scan: hide a workspace whose folder went away, show
    /// one that came back, and keep its child list current.
    pub(super) fn fold_workspace_scanned(&mut self, id: Uuid, children: Option<Vec<String>>) {
        self.workspace_scans_in_flight.remove(&id);
        if self.state.find_workspace(id).is_none() {
            return;
        }
        match children {
            None => {
                self.workspace_children.remove(&id);
                if self.state.hidden_workspaces.insert(id) {
                    self.rebuild_rows();
                    if self.state.selection == Selection::Workspace(id) {
                        self.select_after_row_vanished();
                    } else {
                        self.sync_sidebar_index();
                    }
                    self.watch_sync();
                    self.redraw = true;
                }
            }
            Some(children) => {
                let came_back = self.state.hidden_workspaces.remove(&id);
                if let Some(Some(chosen)) = self.start_in.get(&id)
                    && !children.contains(chosen)
                {
                    self.start_in.insert(id, None);
                }
                let changed = self.workspace_children.get(&id) != Some(&children);
                self.workspace_children.insert(id, children);
                if came_back {
                    self.rebuild_rows();
                    self.sync_sidebar_index();
                    self.watch_sync();
                }
                if came_back || changed {
                    self.redraw = true;
                }
            }
        }
    }

    /// The START IN choice for a workspace: `None` is its root.
    pub fn start_in_choice(&self, id: Uuid) -> Option<&str> {
        self.start_in.get(&id).and_then(|c| c.as_deref())
    }

    /// Advance START IN to the next choice: root, then each child repository
    /// in name order, then back to the root.
    pub(super) fn cycle_start_in(&mut self) {
        let Some(id) = self.state.selection.workspace_id() else {
            return;
        };
        let children = self
            .workspace_children
            .get(&id)
            .cloned()
            .unwrap_or_default();
        let next = match self.start_in_choice(id) {
            None => children.first().cloned(),
            Some(current) => children
                .iter()
                .position(|c| c == current)
                .and_then(|i| children.get(i + 1))
                .cloned(),
        };
        self.start_in.insert(id, next);
        self.redraw = true;
    }

    /// Where a new window for the current selection opens: the selected
    /// repository or worktree, or the workspace's START IN folder. `None` when
    /// nothing is selected or the chosen folder is gone — no action may launch
    /// into a folder that does not exist.
    pub(super) fn launch_dir(&self) -> Option<String> {
        if let Some(workspace) = self.state.selected_workspace() {
            let root = crate::util::expanduser(&workspace.path);
            let dir = match self.start_in_choice(workspace.id) {
                Some(child) => root.join(child),
                None => root,
            };
            return dir.is_dir().then(|| dir.to_string_lossy().into_owned());
        }
        self.state.selected_path()
    }

    /// Whether `path` is a tracked workspace's own folder — its session list
    /// then covers every folder below it.
    pub(super) fn is_workspace_path(&self, path: &str) -> bool {
        self.state.workspaces().iter().any(|w| w.path == path)
    }

    /// The path a session's own operations (resume, refresh, rename, delete)
    /// run against. On a workspace pane that is the folder the session was
    /// started in, which Claude looks it up by; elsewhere it is the pane's.
    pub(super) fn session_home(&self, pane_path: &str, session: &ClaudeSession) -> String {
        if self.is_workspace_path(pane_path)
            && let Some(cwd) = session.cwd.as_deref()
        {
            return cwd.to_string();
        }
        pane_path.to_string()
    }

    /// The relative folder a workspace session card names (`api/`), or
    /// `None` for a session at the workspace root or on any other pane.
    pub fn session_subdir(&self, session: &ClaudeSession) -> Option<String> {
        let workspace = self.state.selected_workspace()?;
        let cwd = session.cwd.as_deref()?;
        let root = crate::state::resolve(&workspace.path);
        let rest = Path::new(cwd).strip_prefix(&root).ok()?;
        let rest = rest.to_string_lossy();
        (!rest.is_empty()).then(|| format!("{rest}/"))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn child_repositories_lists_git_children_sorted() {
        let dir = tempfile::tempdir().unwrap();
        for name in ["web", "api"] {
            std::fs::create_dir_all(dir.path().join(name).join(".git")).unwrap();
        }
        std::fs::create_dir(dir.path().join("notes")).unwrap();
        std::fs::write(dir.path().join("README"), "x").unwrap();
        assert_eq!(
            child_repositories(dir.path()),
            Some(vec!["api".to_string(), "web".to_string()])
        );
        assert_eq!(child_repositories(&dir.path().join("gone")), None);
    }

    #[test]
    fn count_line_wording() {
        assert_eq!(count_line(0), "No repositories inside");
        assert_eq!(count_line(1), "1 repository inside");
        assert_eq!(count_line(3), "3 repositories inside");
    }
}
