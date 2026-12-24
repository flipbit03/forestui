//! Workspaces (issue #74): plain folders tracked for running agents in.
//!
//! A workspace is the Claude half of forestui on any directory — no git of
//! its own — that folds open onto the git repositories directly inside it
//! (Revision 2, R1–R3). Those are ordinary repositories, discovered by the
//! workspace's child scan and adopted here; a workspace itself is never
//! handed to anything that takes a `Repository`.

use super::App;
use crate::event::AppEvent;
use crate::models::{ClaudeSession, Repository, Selection, Workspace};
use crate::services::claude_session::SessionScope;
use std::path::Path;
use uuid::Uuid;

/// The direct children of `dir` that hold a git repository, sorted by name —
/// what "N repositories inside" counts and the tree shows. `None` when the
/// folder itself is missing, and an error when the folder is there but could
/// not be listed — which must never read as "no repositories" and hide the
/// whole tree. Blocking; run off the loop.
pub fn child_repositories(dir: &Path) -> std::io::Result<Option<Vec<String>>> {
    if !dir.is_dir() {
        return Ok(None);
    }
    let mut children: Vec<String> = std::fs::read_dir(dir).map(|entries| {
        entries
            .flatten()
            // A main checkout only: its `.git` is a folder. A linked
            // worktree or a submodule has a `.git` *file*, and is part
            // of another repository already — adopting it would show
            // one checkout twice.
            .filter(|entry| {
                let path = entry.path();
                path.is_dir() && path.join(".git").is_dir()
            })
            .filter_map(|entry| entry.file_name().to_str().map(str::to_string))
            .collect()
    })?;
    children.sort();
    Ok(Some(children))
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
    pub(super) fn fold_workspace_scan_failed(&mut self, id: Uuid) {
        // A change asked for since still gets its look.
        if self.scans.workspaces.finish(&id) {
            self.scan_workspace(id);
        }
    }

    /// Track a new workspace and select it.
    pub(super) fn add_workspace(&mut self, path: String, name: String) {
        let workspace = Workspace::new(name.trim().to_string(), path);
        let id = workspace.id;
        self.state.add_workspace(workspace);
        self.report_save_error();
        self.state.select_workspace(id);
        self.refresh_sidebar_and_detail();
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
        let children = self.state.all_repositories_in(id);
        self.state.remove_workspace(id);
        self.workspace_children.remove(&id);
        self.collapsed.remove(&id);
        for child in &children {
            self.collapsed.remove(child);
            self.watch.git_common.remove(child);
        }
        self.rebuild_rows();
        self.select_after_row_vanished();
        self.watch_sync();
        // Announced only once the write landed: a removal that was never
        // saved comes back on the next launch.
        self.notify_saved(format!("Removed workspace '{name}'"));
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
        }
        // The row under the cursor can be a header that selects nothing; the
        // pane must still let go of the vanished workspace.
        if self.state.selection == Selection::None {
            self.reload_detail();
        }
    }

    /// Check one workspace's folder in the background: whether it exists, and
    /// which of its direct children are repositories.
    pub(super) fn scan_workspace(&mut self, id: Uuid) {
        let Some(workspace) = self.state.find_workspace(id) else {
            return;
        };
        if !self.scans.workspaces.request(&id) {
            return;
        }
        let path = crate::util::expanduser(&workspace.path);
        self.tx.send_from_blocking(
            move || child_repositories(&path),
            move |scanned| match scanned {
                Some(Ok(children)) => AppEvent::WorkspaceScanned { id, children },
                // "Could not check" must never read as "the folder is gone":
                // that would hide a workspace whose folder is right there.
                Some(Err(_)) | None => AppEvent::WorkspaceScanFailed { id },
            },
        );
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
        let owed = self.scans.workspaces.finish(&id);
        if self.state.find_workspace(id).is_none() {
            return;
        }
        // The folder changed again while this scan ran: look once more. A
        // "missing" result is not applied meanwhile — a folder swapped in
        // place reads as missing for an instant, and hiding it would move
        // the selection — but a listing is: it is never worse than the one
        // on screen, and a workspace whose children keep changing must not
        // sit at "Scanning…" for ever.
        if owed {
            self.scan_workspace(id);
            if children.is_none() {
                return;
            }
        }
        match children {
            None => {
                self.workspace_children.remove(&id);
                if self.state.hidden_workspaces.insert(id) {
                    self.rebuild_rows();
                    // The workspace, or a repository or worktree inside it,
                    // was selected: its row is gone with the subtree.
                    let inside = self
                        .state
                        .selection
                        .repository_id()
                        .and_then(|repo| self.state.find_repository(repo))
                        .and_then(|repo| self.state.workspace_of(repo))
                        .is_some_and(|w| w.id == id);
                    if inside || self.state.selection == Selection::Workspace(id) {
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
                let changed = self.workspace_children.get(&id) != Some(&children);
                let tree_changed = self.adopt_workspace_children(id, &children, came_back);
                self.workspace_children.insert(id, children);
                if came_back || tree_changed {
                    self.rebuild_rows();
                    let selection_hidden = self
                        .state
                        .selection
                        .repository_id()
                        .is_some_and(|repo| self.state.hidden_repositories.contains(&repo));
                    if selection_hidden {
                        self.select_after_row_vanished();
                    } else {
                        self.sync_sidebar_index();
                    }
                    self.watch_sync();
                }
                // Any change in the folder can take a session's folder away or
                // bring it back — a plain or nested one too, which the
                // child-repository list does not show.
                if self.state.selection == Selection::Workspace(id) {
                    let before = self.missing_homes.clone();
                    self.note_missing_homes();
                    if self.missing_homes != before {
                        self.redraw = true;
                    }
                }
                if came_back || changed || tree_changed {
                    self.redraw = true;
                }
            }
        }
    }

    /// Bring the tracked repositories in line with a workspace's listing
    /// (issue #74 R2, R3, R10): a repository folder that appeared is tracked
    /// (or, already tracked at the top level under another spelling, moved
    /// here), one that went away is hidden — never untracked, so it comes
    /// back with its worktree names — and one that came back is shown.
    /// Runs on the main loop, the config's single writer, so two scans
    /// landing together can never track one folder twice. Whether the tree
    /// changed.
    pub(super) fn adopt_workspace_children(
        &mut self,
        id: Uuid,
        children: &[String],
        workspace_came_back: bool,
    ) -> bool {
        let Some(workspace) = self.state.find_workspace(id) else {
            return false;
        };
        let root = crate::util::expanduser(&workspace.path);
        let mut changed = false;
        // Repositories new to the tree or back in it: each is listed again,
        // and its git folder looked up if that never worked — with no timer,
        // nothing else would.
        let mut adopted = Vec::new();
        let mut new_repositories: Vec<(Uuid, std::path::PathBuf)> = Vec::new();
        let mut pending: Vec<Repository> = Vec::new();
        // Every tracked repository's resolved folder, worked out once and
        // only if some child is new to the tree.
        let mut resolved_repositories: Option<Vec<(Uuid, std::path::PathBuf, bool)>> = None;
        for name in children {
            let path = root.join(name);
            let spelled = path.to_string_lossy().into_owned();
            let same = self
                .state
                .repositories()
                .iter()
                .find(|r| crate::util::expanduser(&r.source_path) == path)
                .map(|r| r.id);
            if let Some(repo_id) = same {
                let back = self.state.hidden_repositories.remove(&repo_id) || workspace_came_back;
                if back {
                    adopted.push(repo_id);
                }
                changed |= back;
                continue;
            }
            // A top-level repository added through another spelling of this
            // folder (a symlink) moves here instead of being tracked twice.
            // One already inside a workspace stays where it is: this child
            // is then only another name for it (`api-link` -> `api`), and
            // moving it would flip it between the two spellings on every
            // scan. Resolving touches the disk, but only for a folder the
            // tree did not have yet.
            let resolved = crate::state::resolve(&spelled);
            let known = resolved_repositories.get_or_insert_with(|| {
                self.state
                    .repositories()
                    .iter()
                    .map(|r| {
                        (
                            r.id,
                            crate::state::resolve(&r.source_path),
                            self.state.workspace_of(r).is_some(),
                        )
                    })
                    .collect()
            });
            let already = known
                .iter()
                .find(|(_, path, _)| *path == resolved)
                .map(|(id, _, inside)| (*id, *inside))
                .or_else(|| {
                    new_repositories
                        .iter()
                        .find(|(_, path)| *path == resolved)
                        .map(|(id, _)| (*id, true))
                });
            match already {
                Some((_, true)) => continue,
                Some((repo_id, false)) => {
                    self.state.rehome_repository(repo_id, spelled);
                    self.state.hidden_repositories.remove(&repo_id);
                    adopted.push(repo_id);
                    if let Some(entry) = known.iter_mut().find(|(id, _, _)| *id == repo_id) {
                        entry.2 = true;
                    }
                }
                None => {
                    let repo = Repository::new(name.clone(), spelled);
                    adopted.push(repo.id);
                    new_repositories.push((repo.id, resolved));
                    pending.push(repo);
                }
            }
            changed = true;
        }
        self.state.add_repositories(pending);
        for repo_id in self.state.all_repositories_in(id) {
            let present = self
                .state
                .find_repository(repo_id)
                .and_then(|r| {
                    crate::util::expanduser(&r.source_path)
                        .file_name()
                        .map(|n| n.to_string_lossy().into_owned())
                })
                .is_some_and(|folder| children.contains(&folder));
            if !present {
                changed |= self.state.hidden_repositories.insert(repo_id);
            }
        }
        if !adopted.is_empty() {
            self.report_save_error();
            for repo_id in adopted {
                self.scan_worktrees(repo_id);
            }
            self.resolve_git_common_dirs();
        }
        changed
    }

    /// Where a new window for the current selection opens: the selected
    /// workspace, repository or worktree's own folder (issue #74 R6). `None`
    /// when nothing is selected or a workspace's folder is gone — no action
    /// may launch into a folder that does not exist.
    pub(super) fn launch_dir(&self) -> Option<String> {
        if let Some(workspace) = self.state.selected_workspace() {
            let root = crate::util::expanduser(&workspace.path);
            return root.is_dir().then(|| root.to_string_lossy().into_owned());
        }
        self.state.selected_path()
    }

    /// Note which listed sessions of a workspace were started in a folder
    /// that no longer exists, so their cards can say so without the drawing
    /// code touching the disk.
    pub(super) fn note_missing_homes(&mut self) {
        self.missing_homes.clear();
        if self.workspace_root.is_none() {
            return;
        }
        let missing: Vec<String> = self
            .sessions
            .iter()
            .flatten()
            .filter(|s| self.session_subdir(s).is_some())
            .filter(|s| s.cwd.as_deref().is_some_and(|cwd| !Path::new(cwd).is_dir()))
            .map(|s| s.id.clone())
            .collect();
        self.missing_homes.extend(missing);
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

    /// Where a workspace session card says it ran: a folder below the root
    /// (`api/`, `notes/`), or a worktree of one of the workspace's
    /// repositories (`api:feat`, issue #74 R7). `None` for a session at the
    /// workspace root or on any other pane. Pure: drawing calls it, and the
    /// root was resolved on selection.
    pub fn session_subdir(&self, session: &ClaudeSession) -> Option<String> {
        self.state.selected_workspace()?;
        let cwd = session.cwd.as_deref()?;
        if let Some(root) = self.workspace_root.as_ref()
            && let Ok(rest) = Path::new(cwd).strip_prefix(root)
        {
            let rest = rest.to_string_lossy();
            return (!rest.is_empty()).then(|| format!("{rest}/"));
        }
        let cwd = Path::new(cwd);
        self.workspace_worktree_labels
            .iter()
            .find(|(path, _)| path == cwd)
            .map(|(_, label)| label.clone())
    }

    /// Work out [`Self::workspace_worktree_labels`] for the selected
    /// workspace: resolved, since Claude records a resolved `cwd` and a
    /// forest reached through a symlink (macOS `/tmp`) would never match.
    pub(super) fn refresh_workspace_labels(&mut self) {
        self.workspace_worktree_labels.clear();
        let Some(id) = self.state.selection.workspace_id() else {
            return;
        };
        let labels: Vec<(std::path::PathBuf, String)> = self
            .state
            .repositories()
            .iter()
            .filter(|r| self.state.workspace_of(r).is_some_and(|w| w.id == id))
            .flat_map(|repo| {
                repo.worktrees.iter().map(move |w| {
                    (
                        crate::state::resolve(&w.path),
                        format!("{}:{}", repo.name, w.name),
                    )
                })
            })
            .collect();
        self.workspace_worktree_labels = labels;
    }

    /// The worktree folders of a workspace's repositories: outside the
    /// workspace's own folder, yet part of its tree (issue #74 R7), so its
    /// session list reads them too.
    pub fn workspace_worktree_paths(&self, id: Uuid) -> Vec<String> {
        self.state
            .repositories()
            .iter()
            .filter(|r| self.state.workspace_of(r).is_some_and(|w| w.id == id))
            .flat_map(|r| r.worktrees.iter().map(|w| w.path.clone()))
            .collect()
    }

    /// The sessions a pane lists: everything below a workspace, a repository's
    /// or a worktree's own otherwise.
    pub(super) fn pane_scope(&self, pane_path: &str) -> SessionScope {
        if self.is_workspace_path(pane_path) {
            SessionScope::Under(pane_path.to_string())
        } else {
            SessionScope::Exact(pane_path.to_string())
        }
    }

    /// [`Self::session_scope`] for a session listed on the pane by id; one no
    /// longer listed is looked up as the pane's own.
    pub(super) fn scope_of(&self, pane_path: &str, session_id: &str) -> SessionScope {
        match self.sessions.iter().flatten().find(|s| s.id == session_id) {
            Some(session) => self.session_scope(pane_path, session),
            None => self.pane_scope(pane_path),
        }
    }

    /// Where a session's own operations (refresh, rename, delete) look for it.
    /// On a workspace pane, a session inside the workspace's folder is found
    /// across the workspace the way the list found it; one in a repository's
    /// worktree is found at that worktree. Elsewhere it is the pane's own path.
    pub fn session_scope(&self, pane_path: &str, session: &ClaudeSession) -> SessionScope {
        if self.is_workspace_path(pane_path)
            && let Some(cwd) = session.cwd.as_deref()
        {
            let root = crate::util::expanduser(pane_path);
            let inside = self
                .workspace_root
                .as_ref()
                .is_some_and(|r| Path::new(cwd).starts_with(r))
                || Path::new(cwd).starts_with(&root);
            if !inside {
                return SessionScope::Exact(cwd.to_string());
            }
            return SessionScope::Under(pane_path.to_string());
        }
        SessionScope::Exact(pane_path.to_string())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::app::detail::{Action, DetailItem, DetailNode};
    use crate::app::test_support::{app_with_fixture, key};
    use crate::app::{Focus, SidebarRow};
    use ratatui::crossterm::event::KeyCode;

    /// The fixture app plus a workspace `acme` holding repositories `api` and
    /// `web` and a plain folder `notes`, selected and scanned.
    fn with_workspace() -> (tempfile::TempDir, App, Uuid, std::path::PathBuf) {
        let (dir, mut app) = app_with_fixture();
        let root = std::fs::canonicalize(dir.path()).unwrap().join("acme");
        for child in ["api/.git", "web/.git", "notes"] {
            std::fs::create_dir_all(root.join(child)).unwrap();
        }
        app.add_workspace(root.to_string_lossy().to_string(), "acme".into());
        let id = app.state.workspaces()[0].id;
        let children = child_repositories(&root).unwrap();
        app.fold_workspace_scanned(id, children);
        (dir, app, id, root)
    }

    fn sections(app: &App) -> Vec<&'static str> {
        crate::app::detail::content(app)
            .into_iter()
            .filter_map(|node| match node {
                DetailNode::Section(name) => Some(name),
                _ => None,
            })
            .collect()
    }

    #[tokio::test]
    async fn workspace_rows_follow_every_repository_row() {
        let (_dir, mut app, id, _) = with_workspace();
        app.handle_key(key(KeyCode::Char('A')));
        let kinds: Vec<&str> = app
            .rows
            .iter()
            .map(|row| match row {
                SidebarRow::Repository { .. } => "repo",
                SidebarRow::Worktree { .. } => "wt",
                SidebarRow::Workspace { .. } => "ws",
                SidebarRow::ArchivedHeader => "archived",
                SidebarRow::ArchivedWorktree { .. } => "old",
            })
            .collect();
        // The workspace folds open onto `api` and `web` (issue #74 R1),
        // ahead of the archived section.
        assert_eq!(
            kinds,
            ["repo", "wt", "wt", "ws", "repo", "repo", "archived", "old"]
        );
        assert_eq!(app.state.selection, Selection::Workspace(id));
        assert_eq!(
            app.rows[app.sidebar_index].selection(),
            Some(Selection::Workspace(id))
        );
    }

    #[tokio::test]
    async fn the_workspace_pane_is_the_claude_half() {
        let (_dir, app, _, _) = with_workspace();
        assert_eq!(
            sections(&app),
            [
                "WORKSPACE",
                "LOCATION",
                "OPEN IN",
                "CLAUDE: NEW SESSION",
                "CLAUDE: RECENT SESSIONS",
                "MANAGE"
            ]
        );
        let items = app.detail_items();
        assert_eq!(
            items[0..3],
            [
                DetailItem::Action(Action::Editor),
                DetailItem::Action(Action::Terminal),
                DetailItem::Action(Action::Files),
            ]
        );
        assert_eq!(
            items.last(),
            Some(&DetailItem::Action(Action::RemoveWorkspace))
        );
        for git_only in [Action::Sync, Action::AddWorktree, Action::RefreshIssues] {
            assert!(!items.contains(&DetailItem::Action(git_only)));
        }
        let text: String = crate::app::detail::content(&app)
            .into_iter()
            .filter_map(|node| match node {
                DetailNode::Text { text, .. } => Some(text),
                _ => None,
            })
            .collect::<Vec<_>>()
            .join("\n");
        assert!(text.contains("Workspace: acme"), "{text}");
        assert!(text.contains("2 repositories inside"), "{text}");
    }

    /// New windows open in the selected node's own folder (issue #74 R6):
    /// the workspace's root, or a repository inside it — and never in a
    /// workspace folder that is gone.
    #[tokio::test]
    async fn every_launch_runs_in_the_selected_nodes_own_folder() {
        let (_dir, mut app, _, root) = with_workspace();
        let at = |p: &std::path::Path| Some(p.to_string_lossy().to_string());
        assert_eq!(app.launch_dir(), at(&root));
        let api = repo_named(&app, "api");
        app.state.select_repository(api);
        assert_eq!(app.launch_dir(), at(&root.join("api")));
        let workspace = app.state.workspaces()[0].id;
        app.state.select_workspace(workspace);
        std::fs::rename(&root, root.with_extension("away")).unwrap();
        assert_eq!(app.launch_dir(), None, "never launch into a missing folder");
    }

    fn repo_named(app: &App, name: &str) -> Uuid {
        app.state
            .repositories()
            .iter()
            .find(|r| r.name == name)
            .map(|r| r.id)
            .unwrap()
    }

    fn row_names(app: &App) -> Vec<String> {
        app.rows
            .iter()
            .map(|row| match row {
                SidebarRow::Repository { name, depth, .. } => format!("{depth}:{name}"),
                SidebarRow::Worktree { name, depth, .. } => format!("{depth}:└{name}"),
                SidebarRow::Workspace { name, .. } => format!("ws:{name}"),
                SidebarRow::ArchivedHeader => "archived".into(),
                SidebarRow::ArchivedWorktree { name, .. } => format!("old:{name}"),
            })
            .collect()
    }

    /// The scan adopts each repository directly inside (R2) as an ordinary
    /// repository, by folder name (R13.5), one level deep; a plain folder
    /// gets no node, and the worktrees of a repository inside sit one level
    /// deeper still. Folding works at each level.
    #[tokio::test]
    async fn the_workspace_is_a_tree_of_its_repositories() {
        let (_dir, mut app, id, root) = with_workspace();
        let api = repo_named(&app, "api");
        assert_eq!(
            app.state
                .find_repository(api)
                .map(|r| r.source_path.clone()),
            Some(root.join("api").to_string_lossy().to_string())
        );
        app.state.add_worktree(
            api,
            crate::models::Worktree::new("feat".into(), "feat".into(), "/f/acme/api/feat".into()),
        );
        app.rebuild_rows();
        let names = row_names(&app);
        let at = names.iter().position(|n| n == "ws:acme").unwrap();
        assert_eq!(names[at..at + 4], ["ws:acme", "1:api", "1:└feat", "1:web"]);
        assert!(!names.iter().any(|n| n.contains("notes")), "{names:?}");

        // Folding `api` hides its worktree; folding the workspace hides all.
        let api_row = app
            .rows
            .iter()
            .position(|r| matches!(r, SidebarRow::Repository { id, .. } if *id == api))
            .unwrap();
        app.toggle_collapsed(api_row);
        assert!(!row_names(&app).contains(&"1:└feat".to_string()));
        app.toggle_collapsed(at);
        let names = row_names(&app);
        assert_eq!(names.last().map(String::as_str), Some("ws:acme"));
        app.toggle_collapsed(at);
        assert!(row_names(&app).contains(&"1:api".to_string()));

        // Folding the workspace away from a selected repository inside it
        // selects the workspace.
        app.state.select_repository(api);
        app.toggle_collapsed(at);
        assert_eq!(app.state.selection, Selection::Workspace(id));
    }

    /// Membership is the folder's parent (R2): a direct child only, with a
    /// path boundary — `acme-other/x` and `acme/services/x` are not in it.
    #[tokio::test]
    async fn a_repository_belongs_to_the_workspace_it_sits_directly_in() {
        let (_dir, app, id, root) = with_workspace();
        let member = |path: std::path::PathBuf| {
            let repo = Repository::new("x".into(), path.to_string_lossy().to_string());
            app.state.workspace_of(&repo).map(|w| w.id)
        };
        assert_eq!(member(root.join("x")), Some(id));
        assert_eq!(member(root.join("services").join("x")), None);
        assert_eq!(member(root.with_file_name("acme-other").join("x")), None);
        assert_eq!(member(root.clone()), None, "the workspace folder itself");
    }

    /// A top-level repository that turns out to sit in a new workspace moves
    /// under it — same entry, same worktree labels, no duplicate (R3) — even
    /// when it was added through a symlink; removing the workspace untracks
    /// every repository inside, with their pins, and touches no folder.
    #[tokio::test]
    async fn adding_a_workspace_absorbs_its_repositories_and_removing_untracks_them() {
        let (dir, mut app) = app_with_fixture();
        let base = std::fs::canonicalize(dir.path()).unwrap();
        let root = base.join("acme");
        for child in ["api/.git", "web/.git"] {
            std::fs::create_dir_all(root.join(child)).unwrap();
        }
        std::os::unix::fs::symlink(root.join("web"), base.join("web-link")).unwrap();
        let api = Repository::new("api".into(), root.join("api").to_string_lossy().to_string());
        let api_id = api.id;
        app.state.add_repository(api);
        let web = Repository::new(
            "web".into(),
            base.join("web-link").to_string_lossy().to_string(),
        );
        let web_id = web.id;
        app.state.add_repository(web);
        let wt_path = "/f/api/kept".to_string();
        app.state.add_worktree(
            api_id,
            crate::models::Worktree::new("kept".into(), "kept".into(), wt_path.clone()),
        );
        app.state.toggle_pin(&wt_path, "s1");
        let before = app.state.repositories().len();

        app.add_workspace(root.to_string_lossy().to_string(), "acme".into());
        let id = app.state.workspaces()[0].id;
        app.fold_workspace_scanned(id, child_repositories(&root).unwrap());
        assert_eq!(app.state.repositories().len(), before, "no duplicates");
        let inside: Vec<Uuid> = app.state.repositories_in(id).iter().map(|r| r.id).collect();
        assert!(
            inside.contains(&api_id) && inside.contains(&web_id),
            "{inside:?}"
        );
        assert_eq!(
            app.state
                .find_repository(web_id)
                .map(|r| r.source_path.clone()),
            Some(root.join("web").to_string_lossy().to_string()),
            "the symlinked spelling moved to the workspace's"
        );
        assert_eq!(
            app.state.find_repository(api_id).map(|r| r.worktrees.len()),
            Some(1),
            "worktree labels kept"
        );

        app.remove_workspace(id);
        assert!(app.state.find_repository(api_id).is_none());
        assert!(app.state.find_repository(web_id).is_none());
        assert!(app.state.pinned_for(&wt_path).is_empty(), "pins dropped");
        assert!(root.join("api/.git").is_dir() && root.join("web/.git").is_dir());
    }

    /// A repository inside that goes away is hidden, not untracked (R10),
    /// and comes back with its worktree names; a hidden workspace hides its
    /// whole subtree.
    #[tokio::test]
    async fn a_vanished_repository_returns_as_it_was() {
        let (_dir, mut app, id, root) = with_workspace();
        let api = repo_named(&app, "api");
        app.state.add_worktree(
            api,
            crate::models::Worktree::new("named".into(), "b".into(), "/f/acme/api/x".into()),
        );
        app.state.select_repository(api);
        std::fs::rename(root.join("api"), root.join("api.away")).unwrap();
        app.fold_workspace_scanned(id, child_repositories(&root).unwrap());
        assert!(app.state.hidden_repositories.contains(&api));
        assert!(app.state.find_repository(api).is_some(), "kept");
        assert!(!row_names(&app).contains(&"1:api".to_string()));
        assert_ne!(
            app.state.selection,
            Selection::Repository(api),
            "selection moved off"
        );

        std::fs::rename(root.join("api.away"), root.join("api")).unwrap();
        app.fold_workspace_scanned(id, child_repositories(&root).unwrap());
        assert!(!app.state.hidden_repositories.contains(&api));
        assert!(row_names(&app).contains(&"1:└named".to_string()));

        app.fold_workspace_scanned(id, None);
        assert!(!row_names(&app).iter().any(|n| n.starts_with("1:")));
    }

    /// Only a main checkout is a repository of the tree: a linked worktree
    /// or a submodule (a `.git` *file*) belongs to another repository.
    #[test]
    fn a_linked_worktree_inside_is_not_a_repository_of_its_own() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(dir.path().join("api/.git")).unwrap();
        std::fs::create_dir_all(dir.path().join("api-hotfix")).unwrap();
        std::fs::write(
            dir.path().join("api-hotfix/.git"),
            "gitdir: ../api/.git/worktrees/x\n",
        )
        .unwrap();
        assert_eq!(
            child_repositories(dir.path()).unwrap(),
            Some(vec!["api".to_string()])
        );
    }

    /// A workspace folder vanishing while a repository inside it is
    /// selected moves the selection off the hidden row.
    #[tokio::test]
    async fn a_hidden_workspace_lets_go_of_a_selection_inside_it() {
        let (_dir, mut app, id, _) = with_workspace();
        let api = repo_named(&app, "api");
        app.state.select_repository(api);
        app.rebuild_rows();
        app.fold_workspace_scanned(id, None);
        assert_ne!(app.state.selection, Selection::Repository(api));
        assert!(
            app.rows
                .get(app.sidebar_index)
                .and_then(SidebarRow::selection)
                .is_none_or(|s| s == app.state.selection),
            "the cursor sits on what is selected"
        );
    }

    /// The archived section follows the tree: a hidden repository's archived
    /// worktrees are not listed, and a workspace repository's carry the
    /// workspace's name.
    #[tokio::test]
    async fn archived_rows_follow_the_tree() {
        let (_dir, mut app, id, _) = with_workspace();
        let api = repo_named(&app, "api");
        let mut old =
            crate::models::Worktree::new("old".into(), "old".into(), "/f/acme/api/old".into());
        old.is_archived = true;
        app.state.add_worktree(api, old);
        app.state.show_archived = true;
        app.rebuild_rows();
        let archived = |app: &App| {
            app.rows
                .iter()
                .filter_map(|r| match r {
                    SidebarRow::ArchivedWorktree { repo_name, .. } => Some(repo_name.clone()),
                    _ => None,
                })
                .collect::<Vec<_>>()
        };
        assert!(
            archived(&app).contains(&"acme:api".to_string()),
            "{:?}",
            archived(&app)
        );
        app.fold_workspace_scanned(id, None);
        assert!(!archived(&app).contains(&"acme:api".to_string()));
    }

    /// Hiding the archived section over a worktree whose repository is folded
    /// away inside its workspace selects the workspace: the row that is there.
    #[tokio::test]
    async fn a_hidden_archived_worktree_falls_back_to_a_row_on_screen() {
        let (_dir, mut app, id, _) = with_workspace();
        let api = repo_named(&app, "api");
        let mut old =
            crate::models::Worktree::new("old".into(), "old".into(), "/f/acme/api/old".into());
        old.is_archived = true;
        let old_id = old.id;
        app.state.add_worktree(api, old);
        for folded in [false, true] {
            if folded {
                app.collapsed.insert(id);
            }
            app.state.show_archived = true;
            app.state.select_worktree(api, old_id);
            app.refresh_sidebar();
            app.handle_key(key(KeyCode::Char('A')));
            let expected = if folded {
                Selection::Workspace(id)
            } else {
                Selection::Repository(api)
            };
            assert_eq!(app.state.selection, expected);
            assert_eq!(app.rows[app.sidebar_index].selection(), Some(expected));
        }
    }

    /// A worktree folder that would land inside another checkout is refused
    /// before git runs (R8's collision).
    #[test]
    fn a_worktree_never_lands_inside_another_checkout() {
        let dir = tempfile::tempdir().unwrap();
        let forest = dir.path().to_path_buf();
        // A top-level repository `acme` with a worktree called `api`.
        std::fs::create_dir_all(forest.join("acme/api")).unwrap();
        std::fs::write(forest.join("acme/api/.git"), "gitdir: x\n").unwrap();
        let target = forest.join("acme/api/feat");
        let none = "/nonexistent";
        assert_eq!(
            crate::app::actions::checkout_holding(&target, &forest, none),
            Some(forest.join("acme/api"))
        );
        assert_eq!(
            crate::app::actions::checkout_holding(&forest.join("web/feat"), &forest, none),
            None
        );
        // A repository cloned inside the forest folder puts its worktrees
        // beside its own checkout, as it always has.
        std::fs::create_dir_all(forest.join("solo/.git")).unwrap();
        let own = forest.join("solo").to_string_lossy().to_string();
        assert_eq!(
            crate::app::actions::checkout_holding(&forest.join("solo/feat"), &forest, &own),
            None
        );
    }

    /// On a terminal too narrow for the chosen width, a press and release on
    /// the divider without moving it saves nothing and keeps the choice.
    #[tokio::test]
    async fn a_click_on_a_clamped_divider_keeps_the_chosen_width() {
        use ratatui::crossterm::event::{KeyModifiers, MouseButton, MouseEvent, MouseEventKind};
        use ratatui::{Terminal, backend::TestBackend};
        let (_dir, mut app, _, _) = with_workspace();
        app.divider.width = 60;
        app.settings.sidebar_width = 60;
        let mut terminal = Terminal::new(TestBackend::new(80, 30)).unwrap();
        terminal.draw(|f| crate::ui::draw(f, &mut app)).unwrap();
        assert_eq!(app.frame.sidebar.width, 40, "drawn at half the body");
        let divider = app.frame.sidebar.right() - 1;
        let at = |kind| MouseEvent {
            kind,
            column: divider,
            row: 10,
            modifiers: KeyModifiers::NONE,
        };
        app.handle_mouse(at(MouseEventKind::Down(MouseButton::Left)));
        app.handle_mouse(at(MouseEventKind::Up(MouseButton::Left)));
        assert_eq!(app.divider.width, 60, "the choice is kept");
        assert_eq!(app.settings.sidebar_width, 60, "nothing saved");
    }

    /// A press anywhere ends a divider drag whose release never arrived.
    #[tokio::test]
    async fn a_lost_release_never_leaves_the_divider_dragging() {
        use ratatui::crossterm::event::{KeyModifiers, MouseButton, MouseEvent, MouseEventKind};
        let (_dir, mut app, _, _) = with_workspace();
        app.divider.dragging = true;
        app.handle_mouse(MouseEvent {
            kind: MouseEventKind::Down(MouseButton::Left),
            column: 80,
            row: 5,
            modifiers: KeyModifiers::NONE,
        });
        assert!(!app.divider.dragging);
    }

    /// Where each card of a workspace says it ran (R7): a folder below the
    /// root, or a repository's worktree outside it; nothing at the root.
    #[tokio::test]
    async fn workspace_cards_say_where_they_ran() {
        let (_dir, mut app, _, root) = with_workspace();
        let api = repo_named(&app, "api");
        app.state.add_worktree(
            api,
            crate::models::Worktree::new("feat".into(), "feat".into(), "/f/acme/api/feat".into()),
        );
        // A forest reached through a symlink: the config spells the link,
        // Claude records the resolved folder.
        let real = root.with_file_name("forest-real");
        std::fs::create_dir_all(real.join("acme/api/linked")).unwrap();
        std::os::unix::fs::symlink(&real, root.with_file_name("forest-link")).unwrap();
        let via_link = root.with_file_name("forest-link").join("acme/api/linked");
        app.state.add_worktree(
            api,
            crate::models::Worktree::new(
                "linked".into(),
                "linked".into(),
                via_link.to_string_lossy().to_string(),
            ),
        );
        app.refresh_workspace_labels();
        let card = |cwd: &str| ClaudeSession {
            id: "c".into(),
            title: "c".into(),
            custom_title: None,
            recent_turns: Vec::new(),
            last_timestamp: chrono::Utc::now(),
            message_count: 1,
            git_branch: None,
            tokens: Default::default(),
            model: None,
            cwd: Some(cwd.to_string()),
        };
        let s = |p: std::path::PathBuf| p.to_string_lossy().to_string();
        assert_eq!(app.session_subdir(&card(&s(root.clone()))), None);
        assert_eq!(
            app.session_subdir(&card(&s(root.join("notes")))).as_deref(),
            Some("notes/")
        );
        assert_eq!(
            app.session_subdir(&card(&s(root.join("api")))).as_deref(),
            Some("api/")
        );
        assert_eq!(
            app.session_subdir(&card("/f/acme/api/feat")).as_deref(),
            Some("api:feat")
        );
        assert_eq!(
            app.session_subdir(&card(&s(real.join("acme/api/linked"))))
                .as_deref(),
            Some("api:linked"),
            "matched on the resolved folder"
        );
        assert_eq!(
            app.workspace_worktree_paths(app.state.workspaces()[0].id),
            ["/f/acme/api/feat".to_string(), s(via_link.clone())]
        );
        // The worktree card's own operations run at the worktree.
        let pane = s(root.clone());
        assert_eq!(
            app.session_scope(&pane, &card("/f/acme/api/feat")),
            SessionScope::Exact("/f/acme/api/feat".to_string())
        );
        assert_eq!(
            app.session_scope(&pane, &card(&s(root.join("api")))),
            SessionScope::Under(pane.clone())
        );
        app.sessions = None;
    }

    #[tokio::test]
    async fn a_missing_folder_hides_the_row_and_its_return_shows_it() {
        let (_dir, mut app, id, root) = with_workspace();
        app.fold_workspace_scanned(id, None);
        assert!(app.state.hidden_workspaces.contains(&id));
        assert!(
            !app.rows
                .iter()
                .any(|r| matches!(r, SidebarRow::Workspace { .. }))
        );
        assert_ne!(
            app.state.selection,
            Selection::Workspace(id),
            "selection moved off"
        );
        assert!(app.state.find_workspace(id).is_some(), "the entry is kept");

        app.fold_workspace_scanned(id, child_repositories(&root).unwrap());
        assert!(!app.state.hidden_workspaces.contains(&id));
        assert!(
            app.rows
                .iter()
                .any(|r| matches!(r, SidebarRow::Workspace { .. }))
        );
        assert_eq!(
            app.state.find_workspace(id).map(|w| w.name.as_str()),
            Some("acme")
        );
    }

    /// A repository inside a workspace is selected as its own kind, and `d`
    /// does nothing there: removing the workspace untracks it (R5).
    #[tokio::test]
    async fn a_repository_inside_a_workspace_has_no_removal_of_its_own() {
        let (_dir, mut app, _, _) = with_workspace();
        let api = repo_named(&app, "api");
        app.state.select_repository(api);
        app.reload_detail();
        assert_eq!(
            app.state.selection_kind(),
            crate::models::SelectionKind::WorkspaceRepository
        );
        app.focus = Focus::Sidebar;
        app.run_binding('d');
        assert!(app.modals.is_empty(), "d opened {:?}", app.modals.last());
        let items = app.detail_items();
        assert!(!items.contains(&DetailItem::Action(Action::RemoveRepository)));
        assert!(items.contains(&DetailItem::Action(Action::AddWorktree)));
        let text: String = crate::app::detail::content(&app)
            .into_iter()
            .filter_map(|node| match node {
                DetailNode::Text { text, .. } => Some(text),
                _ => None,
            })
            .collect::<Vec<_>>()
            .join("\n");
        assert!(text.contains("Workspace:  acme"), "{text}");
        // A top-level repository keeps both.
        let demo = repo_named(&app, "demo");
        app.state.select_repository(demo);
        assert_eq!(
            app.state.selection_kind(),
            crate::models::SelectionKind::Repository
        );
        assert!(
            app.detail_items()
                .contains(&DetailItem::Action(Action::RemoveRepository))
        );
    }

    /// Issue #74 R12: the drawn width is at least 20 columns and at most half
    /// the body, and leaves the detail pane ten columns on a tiny terminal.
    #[test]
    fn the_sidebar_width_is_clamped_where_it_is_drawn() {
        use crate::app::sidebar_width_for;
        assert_eq!(sidebar_width_for(35, 200), 35);
        assert_eq!(sidebar_width_for(5, 200), 20, "the minimum");
        assert_eq!(sidebar_width_for(150, 200), 100, "half the body");
        assert_eq!(sidebar_width_for(35, 50), 25, "half a narrow body");
        assert_eq!(sidebar_width_for(35, 24), 14, "the detail pane keeps 10");
    }

    /// Dragging the divider moves it live and saves once, on release; a
    /// double-click puts it back to 35; a settings file without the key
    /// loads the default.
    #[tokio::test]
    async fn dragging_the_divider_saves_once_on_release() {
        use ratatui::crossterm::event::{KeyModifiers, MouseButton, MouseEvent, MouseEventKind};
        use ratatui::{Terminal, backend::TestBackend};
        let (_dir, mut app, _, _) = with_workspace();
        let mut terminal = Terminal::new(TestBackend::new(120, 30)).unwrap();
        terminal.draw(|f| crate::ui::draw(f, &mut app)).unwrap();
        let divider = app.frame.sidebar.right() - 1;
        let at = |kind, column| MouseEvent {
            kind,
            column,
            row: 10,
            modifiers: KeyModifiers::NONE,
        };
        app.handle_mouse(at(MouseEventKind::Down(MouseButton::Left), divider));
        assert!(app.divider.dragging);
        app.handle_mouse(at(MouseEventKind::Drag(MouseButton::Left), 49));
        assert_eq!(app.divider.width, 50);
        assert_eq!(app.settings.sidebar_width, 35, "not saved mid-drag");
        // Past the limits the divider holds at them.
        app.handle_mouse(at(MouseEventKind::Drag(MouseButton::Left), 2));
        assert_eq!(app.divider.width, 20);
        app.handle_mouse(at(MouseEventKind::Drag(MouseButton::Left), 119));
        assert_eq!(app.divider.width, 60);
        // Released anywhere — here over the detail pane — the drag ends.
        app.handle_mouse(at(MouseEventKind::Up(MouseButton::Left), 44));
        assert!(!app.divider.dragging);
        assert_eq!(app.divider.width, 45);
        assert_eq!(app.settings.sidebar_width, 45, "saved on release");

        terminal.draw(|f| crate::ui::draw(f, &mut app)).unwrap();
        let divider = app.frame.sidebar.right() - 1;
        assert_eq!(divider, 44);
        app.divider.last_press = None;
        app.handle_mouse(at(MouseEventKind::Down(MouseButton::Left), divider));
        app.handle_mouse(at(MouseEventKind::Up(MouseButton::Left), divider));
        app.handle_mouse(at(MouseEventKind::Down(MouseButton::Left), divider));
        assert_eq!(app.divider.width, 35, "a double-click resets");
        assert_eq!(app.settings.sidebar_width, 35);
        assert!(!app.divider.dragging);

        let settings: crate::models::Settings = serde_json::from_str("{}").unwrap();
        assert_eq!(settings.sidebar_width, 35);
    }

    #[tokio::test]
    async fn keys_that_do_not_apply_to_a_workspace_do_nothing() {
        let (_dir, mut app, _, _) = with_workspace();
        app.focus = Focus::Sidebar;
        for hidden in ['w', 'h'] {
            app.run_binding(hidden);
            assert!(app.modals.is_empty(), "{hidden} opened something");
        }
        // `d` asks to remove the workspace, never to delete files.
        app.run_binding('d');
        match app.modals.last() {
            Some(crate::modal::Modal::Confirm(confirm)) => {
                assert_eq!(confirm.title, "Remove Workspace");
                assert!(
                    confirm.message.contains("not touched"),
                    "{}",
                    confirm.message
                );
            }
            other => panic!("expected the remove confirm, got {other:?}"),
        }
    }

    #[tokio::test]
    async fn removing_a_workspace_leaves_its_folder() {
        let (_dir, mut app, id, root) = with_workspace();
        app.remove_workspace(id);
        assert!(app.state.workspaces().is_empty());
        assert!(root.join("api").is_dir(), "the folder is never touched");
        assert!(
            !app.rows
                .iter()
                .any(|r| matches!(r, SidebarRow::Workspace { .. }))
        );
    }

    /// A session in a repository inside a workspace lights both rows; one
    /// in that repository's worktree — outside the workspace's folder —
    /// lights the worktree and the workspace (issue #74 R7); one in a plain
    /// folder inside only the workspace; a sibling that shares the prefix
    /// neither.
    #[tokio::test]
    async fn live_status_belongs_to_every_owning_row() {
        use crate::services::live::{LivePlace, LiveSession};
        let (_dir, mut app, ws, root) = with_workspace();
        let api_id = repo_named(&app, "api");
        let feat = root.with_file_name("forest").join("feat");
        std::fs::create_dir_all(&feat).unwrap();
        let wt = crate::models::Worktree::new(
            "feat".into(),
            "feat".into(),
            feat.to_string_lossy().to_string(),
        );
        let wt_id = wt.id;
        app.state.add_worktree(api_id, wt);
        std::fs::create_dir_all(root.with_file_name("acme-other")).unwrap();
        for (id, cwd) in [
            ("in-api", root.join("api")),
            ("in-feat", feat.clone()),
            ("in-notes", root.join("notes")),
            ("sibling", root.with_file_name("acme-other")),
        ] {
            let mut live = LiveSession::new(id, LivePlace::Elsewhere { pid: 1 });
            live.cwd = cwd.to_string_lossy().to_string();
            app.live.sessions.insert(id.into(), live);
            app.agents
                .tracker
                .observe(id, crate::agent_status::AgentState::Working, 1, false);
        }
        app.rebuild_rows();
        app.agents_index_owners();
        assert!(
            app.agent_glyph_for_rows(&[api_id]).is_some(),
            "the repository row"
        );
        assert!(
            app.agent_glyph_for_rows(&[ws]).is_some(),
            "the workspace row"
        );
        let owners = |id: &str| app.agents_owners_of(id);
        assert_eq!(owners("in-api"), vec![api_id, ws]);
        assert_eq!(owners("in-feat"), vec![wt_id, ws]);
        assert_eq!(owners("in-notes"), vec![ws]);
        assert!(owners("sibling").is_empty());
    }

    /// R13.1: a workspace row is its twisty, then 📁, then the name; its
    /// repositories are indented one level and draw like any repository.
    #[tokio::test]
    async fn the_sidebar_draws_the_workspace_tree() {
        use ratatui::Terminal;
        use ratatui::backend::TestBackend;
        let (_dir, mut app, _, _) = with_workspace();
        let mut terminal = Terminal::new(TestBackend::new(120, 30)).unwrap();
        terminal
            .draw(|frame| crate::ui::draw(frame, &mut app))
            .unwrap();
        let buffer = terminal.backend().buffer().clone();
        let row_of = |needle: &str| {
            (0..buffer.area.height)
                .find(|&y| {
                    let line: String = (0..40)
                        .map(|x| buffer[(x, y)].symbol().to_string())
                        .collect();
                    line.contains(needle)
                })
                .unwrap_or_else(|| panic!("{needle} not drawn"))
        };
        let column_of = |y: u16, needle: &str| {
            (0..40u16)
                .find(|&x| buffer[(x, y)].symbol().starts_with(needle))
                .unwrap_or_else(|| panic!("{needle} not on row {y}"))
        };
        let ws_row = row_of("acme");
        let repo_row = row_of("demo");
        let api_row = row_of("api");
        assert_eq!(buffer[(0, ws_row)].symbol(), "▼");
        assert_eq!(
            buffer[(2, ws_row)].symbol(),
            crate::ui::sidebar::WORKSPACE_MARK
        );
        assert_eq!(column_of(ws_row, "a"), 5);
        assert!(api_row > ws_row);
        assert_eq!(
            column_of(api_row, "a"),
            column_of(repo_row, "d") + 2,
            "a repository inside is indented one level"
        );
    }

    /// A burst of transcript changes rescans once now and once more when the
    /// gap is over — not on every change.
    #[tokio::test]
    async fn transcript_changes_are_throttled() {
        let (_dir, mut app, _, _) = with_workspace();
        let path = app.state.selected_path().unwrap();
        app.scans.sessions.forget_running();
        app.transcript_changed();
        assert!(
            app.scans.sessions.is_running(&path),
            "the first runs at once"
        );
        app.scans.sessions.forget_running();
        app.transcript_changed();
        app.transcript_changed();
        assert!(app.scans.sessions.is_idle(), "inside the gap it waits");
        app.watch_tick();
        assert!(app.scans.sessions.is_idle(), "not owed yet");
        app.watch.sessions_due = Some(std::time::Instant::now());
        app.watch_tick();
        assert!(
            app.scans.sessions.is_running(&path),
            "the trailing scan runs"
        );
        assert!(app.watch.sessions_due.is_none());
    }

    /// D6: a repository is never blocked by name, but the modal says when it
    /// shares one with a workspace.
    #[tokio::test]
    async fn a_repository_named_like_a_workspace_is_allowed_but_noted() {
        let (_dir, app, _, _) = with_workspace();
        let dir = tempfile::tempdir().unwrap();
        let repo = dir.path().join("acme");
        std::fs::create_dir_all(repo.join(".git")).unwrap();
        let mut modal = crate::modal::AddRepositoryModal::for_state(&app.state);
        modal.path.set_value(repo.to_string_lossy().to_string());
        let status = modal.evaluate();
        assert!(status.valid);
        assert_eq!(
            status.message,
            "Adds a Repository: acme (a workspace is also called acme)"
        );
    }

    /// A vanished workspace whose row left the cursor on a header still lets
    /// go of the pane.
    #[tokio::test]
    async fn a_vanished_workspace_never_leaves_its_pane_behind() {
        let (_dir, mut app, id, _) = with_workspace();
        app.state.show_archived = true;
        app.rebuild_rows();
        app.sync_sidebar_index();
        app.fold_workspace_scanned(id, None);
        assert_ne!(app.state.selection, Selection::Workspace(id));
        if app.state.selection == Selection::None {
            assert!(app.workspace_root.is_none(), "the pane let go");
        }
    }

    /// A "missing" result that a newer scan has already superseded (a folder
    /// swapped in place) is not applied: the queued scan decides.
    #[tokio::test]
    async fn a_superseded_missing_result_hides_nothing() {
        let (_dir, mut app, id, _) = with_workspace();
        assert!(app.scans.workspaces.request(&id));
        app.scans.workspaces.defer(&id);
        app.fold_workspace_scanned(id, None);
        assert!(!app.state.hidden_workspaces.contains(&id));
        assert_eq!(
            app.state.selection,
            Selection::Workspace(id),
            "selection kept"
        );
        assert!(app.scans.workspaces.is_running(&id), "the newer scan runs");
    }

    /// Where exits cannot be watched, the tick re-checks liveness while a
    /// displayed session works: a Claude that died mid-turn changes nothing
    /// on disk. Where they can, its exit is the event and nothing polls.
    #[tokio::test]
    async fn liveness_is_rechecked_while_an_agent_works() {
        use crate::services::live::{LivePlace, LiveSession};
        let (_dir, mut app, _, root) = with_workspace();
        let mut live = LiveSession::new("w1", LivePlace::Elsewhere { pid: 1 });
        live.cwd = root.to_string_lossy().to_string();
        app.live.sessions.insert("w1".into(), live);
        app.agents
            .tracker
            .observe("w1", crate::agent_status::AgentState::Working, 1, false);
        app.agents_index_owners();
        // The first tick also notes the heartbeat folder's mtime; only the
        // ticks after it can show what the liveness re-check does.
        app.agents_tick();
        app.scans.live.forget_running();
        app.agents_tick();
        assert!(
            !app.scans.live.is_running(&()),
            "where exits are watched, nothing re-checks on a clock"
        );
        app.live.exits_unwatched = true;
        app.agents_tick();
        assert!(
            app.scans.live.is_running(&()),
            "where they are not, a working agent elsewhere is re-checked"
        );
    }

    /// The resume guard's answer: a Claude still there is offered as the
    /// window to switch to; one definitely gone is resumed where it started.
    #[tokio::test]
    async fn the_resume_check_switches_or_resumes() {
        let (_dir, mut app, _, root) = with_workspace();
        let check = crate::event::ResumeCheck {
            found: Some(Some(crate::services::live::LivePlace::Window {
                window_id: "@7".into(),
                window_name: "acme:api".into(),
            })),
            home: root.join("api").to_string_lossy().to_string(),
            session_id: "s1".into(),
            yolo: false,
            custom_button: None,
            seed: None,
        };
        app.handle_event(crate::event::AppEvent::ResumeChecked(Box::new(
            check.clone(),
        )));
        match app.modals.last() {
            Some(crate::modal::Modal::Confirm(confirm)) => {
                assert_eq!(confirm.title, "Session Already Open")
            }
            other => panic!("expected the Switch offer, got {other:?}"),
        }
        app.modals.clear();
        // Gone, but its folder too: nothing starts, the user is told.
        let gone = crate::event::ResumeCheck {
            found: Some(None),
            home: root.join("deleted").to_string_lossy().to_string(),
            ..check
        };
        let before = app.notifications.len();
        app.resumes.begin_check("s1");
        app.handle_event(crate::event::AppEvent::ResumeChecked(Box::new(gone)));
        assert!(app.modals.is_empty());
        assert!(
            !app.resumes.is_held("s1") && !app.resumes.is_checking("s1"),
            "a resume that could not start frees the next click"
        );
        assert!(app.notifications.len() > before);
        assert!(
            app.notifications
                .last()
                .unwrap()
                .text
                .contains("no longer exists")
        );
    }

    /// A second Resume of the same session right after the first is ignored:
    /// the live map still shows the old Claude until the new one reports.
    #[tokio::test]
    async fn a_second_resume_in_quick_succession_is_ignored() {
        use crate::services::live::{LivePlace, LiveSession};
        let (_dir, mut app, _, root) = with_workspace();
        app.sessions = Some(vec![crate::models::ClaudeSession {
            id: "s1".into(),
            title: "s1".into(),
            custom_title: None,
            recent_turns: Vec::new(),
            last_timestamp: chrono::Utc::now(),
            message_count: 1,
            git_branch: None,
            tokens: Default::default(),
            model: None,
            cwd: Some(root.to_string_lossy().to_string()),
        }]);
        let mut live = LiveSession::new(
            "s1",
            LivePlace::Window {
                window_id: "@3".into(),
                window_name: "acme".into(),
            },
        );
        live.cwd = root.to_string_lossy().to_string();
        app.live.sessions.insert("s1".into(), live);
        app.resumes.hold("s1");
        let path = app.state.selected_path().unwrap();
        assert!(app.guard_open_session(0, &path, false, None), "handled");
        assert!(app.modals.is_empty(), "no second check, no Switch offer");
        assert!(
            app.notifications
                .last()
                .is_some_and(|n| n.text.contains("already being opened")),
            "the ignored click says why"
        );
        // Even once the live scan has dropped the crashed session, a resume
        // already under way still holds the next click off.
        app.live.sessions.clear();
        assert!(app.guard_open_session(0, &path, false, None), "still held");
        // The hold ends when the live map shows the resumed session: from
        // then on the map itself guards it (Switch to it).
        app.handle_event(crate::event::AppEvent::LiveSessions {
            sessions: Some(vec![LiveSession::new(
                "s1",
                LivePlace::Window {
                    window_id: "@9".into(),
                    window_name: "acme".into(),
                },
            )]),
        });
        assert!(!app.resumes.is_held("s1"), "hold released");
    }

    /// A Resume whose "is it gone?" check is running ignores a second click
    /// even after a live scan; a resume started from a crashed window keeps
    /// its hold while the map only shows that old window, and a check that
    /// lands after another resume started starts nothing.
    #[tokio::test]
    async fn a_resume_check_and_its_hold_survive_live_scans() {
        use crate::services::live::{LivePlace, LiveSession};
        let (_dir, mut app, _, root) = with_workspace();
        app.sessions = Some(vec![crate::models::ClaudeSession {
            id: "s1".into(),
            title: "s1".into(),
            custom_title: None,
            recent_turns: Vec::new(),
            last_timestamp: chrono::Utc::now(),
            message_count: 1,
            git_branch: None,
            tokens: Default::default(),
            model: None,
            cwd: Some(root.to_string_lossy().to_string()),
        }]);
        let path = app.state.selected_path().unwrap();
        app.resumes.begin_check("s1");
        app.handle_event(crate::event::AppEvent::LiveSessions {
            sessions: Some(Vec::new()),
        });
        assert!(
            app.guard_open_session(0, &path, false, None),
            "held by the check"
        );
        assert!(
            app.notifications
                .last()
                .is_some_and(|n| n.text.contains("already being opened"))
        );

        // The hold of a started resume, and the crashed window it replaces.
        app.resumes.end_check("s1");
        app.resumes.hold("s1");
        app.resumes.note_stale_place("s1", "@3".into());
        let at = |window: &str| {
            vec![LiveSession::new(
                "s1",
                LivePlace::Window {
                    window_id: window.into(),
                    window_name: "acme".into(),
                },
            )]
        };
        app.handle_event(crate::event::AppEvent::LiveSessions {
            sessions: Some(at("@3")),
        });
        assert!(app.resumes.is_held("s1"), "the old window says nothing");
        // A check that lands now must not start a second Claude.
        let check = crate::event::ResumeCheck {
            found: Some(None),
            home: root.to_string_lossy().to_string(),
            session_id: "s1".into(),
            yolo: false,
            custom_button: None,
            seed: None,
        };
        app.handle_event(crate::event::AppEvent::ResumeChecked(Box::new(check)));
        assert!(
            app.notifications
                .last()
                .is_some_and(|n| n.text.contains("already being opened")),
            "nothing started"
        );
        app.handle_event(crate::event::AppEvent::LiveSessions {
            sessions: Some(at("@9")),
        });
        assert!(!app.resumes.is_held("s1"), "the new window ends it");
        assert!(!app.resumes.has_stale_places());
    }

    /// A listing that lands while a newer scan is queued is still applied
    /// (only a "missing" one waits): a busy folder never sits at
    /// "Scanning…" for ever.
    #[tokio::test]
    async fn a_listing_is_applied_even_with_a_newer_scan_queued() {
        let (_dir, mut app, id, _) = with_workspace();
        app.workspace_children.remove(&id);
        app.scans.workspaces.defer(&id);
        app.fold_workspace_scanned(id, Some(vec!["api".into()]));
        assert_eq!(
            app.workspace_children.get(&id),
            Some(&vec!["api".to_string()])
        );
        assert!(
            app.scans.workspaces.is_running(&id),
            "the newer scan runs too"
        );
    }

    /// A folder check that could not run hides nothing.
    #[tokio::test]
    async fn a_failed_check_is_not_a_missing_folder() {
        let (_dir, mut app, id, _) = with_workspace();
        assert!(app.scans.workspaces.request(&id));
        app.handle_event(crate::event::AppEvent::WorkspaceScanFailed { id });
        assert!(!app.state.hidden_workspaces.contains(&id));
        assert!(!app.scans.workspaces.is_running(&id));
        assert_eq!(app.state.selection, Selection::Workspace(id));
    }

    /// A resync asked of a plan that failed is owed to the next one.
    #[tokio::test]
    async fn a_failed_plan_owes_its_resync() {
        let (_dir, mut app, _, _) = with_workspace();
        app.fold_watch_plan(crate::services::watch_plan::Plan::default(), true);
        assert!(app.watch_resync_owed());
        app.fold_watch_plan(
            crate::services::watch_plan::plan(&app.watch_inputs()),
            false,
        );
        assert!(!app.watch_resync_owed(), "the next plan paid it");
    }

    /// Folder events repaint only through what they change.
    #[tokio::test]
    async fn an_idle_folder_event_does_not_repaint() {
        let (_dir, mut app, _, _) = with_workspace();
        app.redraw = false;
        app.handle_event(crate::event::AppEvent::Fs(vec!["/nowhere/at/all".into()]));
        assert!(!app.redraw);
    }

    /// A card whose folder is gone is known before drawing, never by drawing.
    #[tokio::test]
    async fn missing_session_folders_are_noted_on_the_fold() {
        let (_dir, mut app, _, root) = with_workspace();
        let session = |id: &str, cwd: std::path::PathBuf| crate::models::ClaudeSession {
            id: id.into(),
            title: id.into(),
            custom_title: None,
            recent_turns: Vec::new(),
            last_timestamp: chrono::Utc::now(),
            message_count: 1,
            git_branch: None,
            tokens: Default::default(),
            model: None,
            cwd: Some(cwd.to_string_lossy().to_string()),
        };
        let gone = session("gone", root.join("deleted"));
        let here = session("here", root.join("api"));
        app.meta.path = app.state.selected_path().unwrap();
        app.handle_event(crate::event::AppEvent::Sessions {
            path: app.meta.path.clone(),
            sessions: Some(vec![gone, here]),
        });
        assert!(app.missing_homes.contains("gone"));
        assert!(!app.missing_homes.contains("here"));
    }

    /// Two triggers of one switch back share a reconcile; `r` and lost
    /// events never wait for the gap.
    #[tokio::test]
    async fn only_a_return_shares_a_recent_reconcile() {
        use ratatui::crossterm::event::Event;
        let (_dir, mut app, id, _) = with_workspace();
        app.handle_event(crate::event::AppEvent::Term(Event::FocusGained));
        app.scans.workspaces.forget_running();
        app.handle_event(crate::event::AppEvent::Term(Event::FocusGained));
        assert!(
            !app.scans.workspaces.is_running(&id),
            "a second return shares it"
        );
        app.run_binding('r');
        assert!(app.scans.workspaces.is_running(&id), "r always reconciles");
        app.scans.workspaces.forget_running();
        app.handle_event(crate::event::AppEvent::FsLost(None));
        assert!(
            app.scans.workspaces.is_running(&id),
            "lost events always do"
        );
    }

    #[tokio::test]
    async fn focus_return_rescans_workspaces() {
        let (_dir, mut app, id, _) = with_workspace();
        app.scans.workspaces.forget_running();
        app.handle_event(crate::event::AppEvent::Term(
            ratatui::crossterm::event::Event::FocusGained,
        ));
        assert!(app.scans.workspaces.is_running(&id));
    }

    /// Issue #74 D21: a watcher that cannot start, or cannot watch a folder,
    /// says so once per run and never more.
    #[tokio::test]
    async fn a_watch_failure_is_reported_once() {
        let (_dir, mut app, _, _) = with_workspace();
        let before = app.notifications.len();
        app.handle_event(crate::event::AppEvent::FsLost(Some("ENOSPC".into())));
        app.handle_event(crate::event::AppEvent::FsLost(Some("ENOSPC".into())));
        assert_eq!(app.notifications.len(), before + 1);
        assert!(app.notifications[before].text.contains("ENOSPC"));
    }

    /// Lost events (an overflowed queue) leave nothing to say what changed,
    /// so everything is reconciled — workspaces included.
    #[tokio::test]
    async fn lost_events_reconcile_everything() {
        let (_dir, mut app, id, _) = with_workspace();
        app.scans.workspaces.forget_running();
        app.scans.worktrees.forget_running();
        app.handle_event(crate::event::AppEvent::FsLost(None));
        assert!(app.scans.workspaces.is_running(&id));
        assert!(!app.scans.worktrees.is_idle());
    }

    /// A file written in a workspace's root costs nothing; a folder coming or
    /// going rescans the workspace.
    #[tokio::test]
    async fn only_folders_in_a_workspace_root_rescan_it() {
        let (_dir, mut app, id, root) = with_workspace();
        std::fs::write(root.join("build.log"), "x").unwrap();
        app.scans.workspaces.forget_running();
        app.fold_fs(vec![root.join("build.log")]);
        assert!(!app.scans.workspaces.is_running(&id), "a file rescanned");
        std::fs::create_dir(root.join("infra")).unwrap();
        app.fold_fs(vec![root.join("infra")]);
        assert!(app.scans.workspaces.is_running(&id));
        // A removed entry rescans only if it was known to be a folder: a
        // listed repository, say — not a temp file renamed away.
        app.scans.workspaces.forget_running();
        app.fold_fs(vec![root.join("tmp-123")]);
        assert!(
            !app.scans.workspaces.is_running(&id),
            "a gone file rescanned"
        );
        std::fs::remove_dir_all(root.join("api")).unwrap();
        app.fold_fs(vec![root.join("api")]);
        assert!(
            app.scans.workspaces.is_running(&id),
            "a removed repository rescans"
        );
    }

    #[test]
    fn the_workspace_mark_fills_the_twisty_slot_exactly() {
        use unicode_width::UnicodeWidthStr;
        assert_eq!(crate::ui::sidebar::WORKSPACE_MARK.width(), 2);
    }

    /// A workspace name reaches a shell (`-n`) and tmux. Whatever it holds
    /// stays literal text.
    #[test]
    fn a_hostile_workspace_name_stays_data() {
        let hostile = "it's $(touch /tmp/forestui-ws-pwned); `id` ; x";
        let launch = crate::services::tmux::ClaudeLaunch {
            resume_session_id: None,
            yolo: false,
            custom_command: None,
            custom_prefix: None,
            remote_control: false,
        };
        let line = crate::services::tmux::claude_command_line(&launch, hostile, None);
        let out = std::process::Command::new("/bin/sh")
            .arg("-c")
            .arg(format!("set -- {line}; printf %s \"$3\""))
            .output()
            .expect("the shell runs");
        assert_eq!(String::from_utf8_lossy(&out.stdout), hostile, "{line}");
        assert!(!std::path::Path::new("/tmp/forestui-ws-pwned").exists());
        // The modal refuses a newline outright.
        assert!(crate::models::validate_workspace_name("a\nb").is_some());
    }

    #[test]
    fn child_repositories_lists_git_children_sorted() {
        let dir = tempfile::tempdir().unwrap();
        for name in ["web", "api"] {
            std::fs::create_dir_all(dir.path().join(name).join(".git")).unwrap();
        }
        std::fs::create_dir(dir.path().join("notes")).unwrap();
        std::fs::write(dir.path().join("README"), "x").unwrap();
        assert_eq!(
            child_repositories(dir.path()).unwrap(),
            Some(vec!["api".to_string(), "web".to_string()])
        );
        assert_eq!(child_repositories(&dir.path().join("gone")).unwrap(), None);
    }

    #[test]
    fn count_line_wording() {
        assert_eq!(count_line(0), "No repositories inside");
        assert_eq!(count_line(1), "1 repository inside");
        assert_eq!(count_line(3), "3 repositories inside");
    }
}
