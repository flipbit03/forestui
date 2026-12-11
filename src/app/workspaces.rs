//! Workspaces (issue #74): plain folders tracked for running agents in.
//!
//! A workspace is the Claude half of forestui on any directory — no git, no
//! worktrees, no issues. Everything here keeps the git code paths unaware of
//! it: a workspace is never handed to anything that takes a `Repository`.

use super::App;
use crate::event::AppEvent;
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
        if !self.workspace_scans_in_flight.insert(id) {
            self.workspace_rescan.insert(id);
            return;
        }
        let path = crate::util::expanduser(&workspace.path);
        let tx = self.tx.clone();
        tokio::spawn(async move {
            match tokio::task::spawn_blocking(move || child_repositories(&path)).await {
                Ok(children) => tx.send(AppEvent::WorkspaceScanned { id, children }),
                // "Could not check" must never read as "the folder is gone":
                // that would hide a workspace whose folder is right there.
                Err(_) => tx.send(AppEvent::WorkspaceScanFailed { id }),
            }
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
            self.workspace_rescan.remove(&id);
            return;
        }
        // The folder changed again while this scan ran: look once more. A
        // "missing" result is not applied meanwhile — a folder swapped in
        // place reads as missing for an instant, and hiding it would move
        // the selection — but a listing is: it is never worse than the one
        // on screen, and a workspace whose children keep changing must not
        // sit at "Scanning…" for ever.
        if self.workspace_rescan.remove(&id) {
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

    /// The relative folder a workspace session card names (`api/`), or
    /// `None` for a session at the workspace root or on any other pane.
    /// Pure: drawing calls it, and the root was resolved on selection.
    pub fn session_subdir(&self, session: &ClaudeSession) -> Option<String> {
        self.state.selected_workspace()?;
        let root = self.workspace_root.as_ref()?;
        let cwd = session.cwd.as_deref()?;
        let rest = Path::new(cwd).strip_prefix(root).ok()?;
        let rest = rest.to_string_lossy();
        (!rest.is_empty()).then(|| format!("{rest}/"))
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
        let children = child_repositories(&root);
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
        assert_eq!(kinds, ["repo", "wt", "wt", "ws", "archived", "old"]);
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
                "START IN",
                "OPEN IN",
                "CLAUDE: NEW SESSION",
                "CLAUDE: RECENT SESSIONS",
                "MANAGE"
            ]
        );
        let items = app.detail_items();
        assert_eq!(items[0], DetailItem::Action(Action::StartIn));
        assert_eq!(
            items[1..4],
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

    #[tokio::test]
    async fn start_in_cycles_and_drives_every_launch_folder() {
        let (_dir, mut app, id, root) = with_workspace();
        let at = |p: &std::path::Path| Some(p.to_string_lossy().to_string());
        assert_eq!(app.launch_dir(), at(&root));
        app.cycle_start_in();
        assert_eq!(app.start_in_choice(id), Some("api"));
        assert_eq!(app.launch_dir(), at(&root.join("api")));
        app.cycle_start_in();
        assert_eq!(app.start_in_choice(id), Some("web"));
        app.cycle_start_in();
        assert_eq!(app.start_in_choice(id), None, "back to the root");

        // A chosen child that disappears falls back to the root.
        app.cycle_start_in();
        std::fs::remove_dir_all(root.join("api")).unwrap();
        assert_eq!(app.launch_dir(), None, "never launch into a missing folder");
        app.fold_workspace_scanned(id, child_repositories(&root));
        assert_eq!(app.start_in_choice(id), None);
        assert_eq!(app.launch_dir(), at(&root));

        // Elsewhere the launch folder is the selection's own path.
        let repo_id = app.state.repositories()[0].id;
        app.state.select_repository(repo_id);
        assert_eq!(app.launch_dir(), app.state.selected_path());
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

        app.fold_workspace_scanned(id, child_repositories(&root));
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

    /// Issue #74 D17: a session in a repository inside a workspace lights both
    /// rows; one in a plain folder inside only the workspace; a sibling that
    /// shares the prefix neither.
    #[tokio::test]
    async fn live_status_belongs_to_every_owning_row() {
        use crate::services::live::{LivePlace, LiveSession};
        let (_dir, mut app, ws, root) = with_workspace();
        let api = crate::models::Repository::new(
            "api".into(),
            root.join("api").to_string_lossy().to_string(),
        );
        let api_id = api.id;
        app.state.add_repository(api);
        std::fs::create_dir_all(root.with_file_name("acme-other")).unwrap();
        for (id, cwd) in [
            ("in-api", root.join("api")),
            ("in-notes", root.join("notes")),
            ("sibling", root.with_file_name("acme-other")),
        ] {
            let mut live = LiveSession::new(id, LivePlace::Elsewhere { pid: 1 });
            live.cwd = cwd.to_string_lossy().to_string();
            app.live_sessions.insert(id.into(), live);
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
        assert_eq!(owners("in-notes"), vec![ws]);
        assert!(owners("sibling").is_empty());
    }

    #[tokio::test]
    async fn the_sidebar_draws_the_workspace_mark_in_the_twisty_slot() {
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
        assert_eq!(
            buffer[(0, ws_row)].symbol(),
            crate::ui::sidebar::WORKSPACE_MARK
        );
        assert_eq!(
            column_of(ws_row, "a"),
            column_of(repo_row, "d"),
            "the workspace name lines up with the repository name"
        );
    }

    /// A burst of transcript changes rescans once now and once more when the
    /// gap is over — not on every change.
    #[tokio::test]
    async fn transcript_changes_are_throttled() {
        let (_dir, mut app, _, _) = with_workspace();
        let path = app.state.selected_path().unwrap();
        app.sessions_in_flight.clear();
        app.transcript_changed();
        assert!(
            app.sessions_in_flight.contains(&path),
            "the first runs at once"
        );
        app.sessions_in_flight.clear();
        app.transcript_changed();
        app.transcript_changed();
        assert!(app.sessions_in_flight.is_empty(), "inside the gap it waits");
        app.watch_tick();
        assert!(app.sessions_in_flight.is_empty(), "not owed yet");
        app.watch.sessions_due = Some(std::time::Instant::now());
        app.watch_tick();
        assert!(
            app.sessions_in_flight.contains(&path),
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
        app.workspace_scans_in_flight.insert(id);
        app.workspace_rescan.insert(id);
        app.fold_workspace_scanned(id, None);
        assert!(!app.state.hidden_workspaces.contains(&id));
        assert_eq!(
            app.state.selection,
            Selection::Workspace(id),
            "selection kept"
        );
        assert!(
            app.workspace_scans_in_flight.contains(&id),
            "the newer scan runs"
        );
    }

    /// While a displayed session works, the tick re-checks liveness: a Claude
    /// that died mid-turn changes nothing on disk.
    #[tokio::test]
    async fn liveness_is_rechecked_while_an_agent_works() {
        use crate::services::live::{LivePlace, LiveSession};
        let (_dir, mut app, _, root) = with_workspace();
        let mut live = LiveSession::new("w1", LivePlace::Elsewhere { pid: 1 });
        live.cwd = root.to_string_lossy().to_string();
        app.live_sessions.insert("w1".into(), live);
        app.agents
            .tracker
            .observe("w1", crate::agent_status::AgentState::Working, 1, false);
        app.agents_index_owners();
        app.live_scan_in_flight = false;
        app.agents_tick();
        assert!(
            app.live_scan_in_flight,
            "a working agent elsewhere is re-checked"
        );
    }

    /// The resume guard's answer: a Claude still there is offered as the
    /// window to switch to; one definitely gone is resumed where it started.
    #[tokio::test]
    async fn the_resume_check_switches_or_resumes() {
        let (_dir, mut app, _, root) = with_workspace();
        let check = crate::event::ResumeCheck {
            gone: false,
            home: root.join("api").to_string_lossy().to_string(),
            session_id: "s1".into(),
            yolo: false,
            custom_button: None,
            seed: None,
            window_id: "@7".into(),
            window_name: "acme:api".into(),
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
            gone: true,
            home: root.join("deleted").to_string_lossy().to_string(),
            ..check
        };
        let before = app.notifications.len();
        app.resumes_in_flight
            .insert("s1".into(), std::time::Instant::now());
        app.handle_event(crate::event::AppEvent::ResumeChecked(Box::new(gone)));
        assert!(app.modals.is_empty());
        assert!(
            !app.resumes_in_flight.contains_key("s1"),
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
        app.live_sessions.insert("s1".into(), live);
        app.resumes_in_flight
            .insert("s1".into(), std::time::Instant::now());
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
        app.live_sessions.clear();
        assert!(app.guard_open_session(0, &path, false, None), "still held");
        // The hold ends when the live map shows the resumed session: from
        // then on the map itself guards it (Switch to it).
        app.handle_event(crate::event::AppEvent::LiveSessions {
            sessions: vec![LiveSession::new(
                "s1",
                LivePlace::Window {
                    window_id: "@9".into(),
                    window_name: "acme".into(),
                },
            )],
        });
        assert!(!app.resumes_in_flight.contains_key("s1"), "hold released");
    }

    /// A listing that lands while a newer scan is queued is still applied
    /// (only a "missing" one waits): a busy folder never sits at
    /// "Scanning…" for ever.
    #[tokio::test]
    async fn a_listing_is_applied_even_with_a_newer_scan_queued() {
        let (_dir, mut app, id, _) = with_workspace();
        app.workspace_children.remove(&id);
        app.workspace_rescan.insert(id);
        app.fold_workspace_scanned(id, Some(vec!["api".into()]));
        assert_eq!(
            app.workspace_children.get(&id),
            Some(&vec!["api".to_string()])
        );
        assert!(
            app.workspace_scans_in_flight.contains(&id),
            "the newer scan runs too"
        );
    }

    /// A folder check that could not run hides nothing.
    #[tokio::test]
    async fn a_failed_check_is_not_a_missing_folder() {
        let (_dir, mut app, id, _) = with_workspace();
        app.workspace_scans_in_flight.insert(id);
        app.handle_event(crate::event::AppEvent::WorkspaceScanFailed { id });
        assert!(!app.state.hidden_workspaces.contains(&id));
        assert!(!app.workspace_scans_in_flight.contains(&id));
        assert_eq!(app.state.selection, Selection::Workspace(id));
    }

    /// A resync asked of a plan that failed is owed to the next one.
    #[tokio::test]
    async fn a_failed_plan_owes_its_resync() {
        let (_dir, mut app, _, _) = with_workspace();
        app.fold_watch_plan(crate::app::watch::Plan::default(), true);
        assert!(app.watch_resync_owed());
        app.fold_watch_plan(crate::app::watch::plan(&app.watch_inputs()), false);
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
        app.workspace_scans_in_flight.clear();
        app.handle_event(crate::event::AppEvent::Term(Event::FocusGained));
        assert!(
            !app.workspace_scans_in_flight.contains(&id),
            "a second return shares it"
        );
        app.run_binding('r');
        assert!(
            app.workspace_scans_in_flight.contains(&id),
            "r always reconciles"
        );
        app.workspace_scans_in_flight.clear();
        app.handle_event(crate::event::AppEvent::FsLost(None));
        assert!(
            app.workspace_scans_in_flight.contains(&id),
            "lost events always do"
        );
    }

    #[tokio::test]
    async fn focus_return_rescans_workspaces() {
        let (_dir, mut app, id, _) = with_workspace();
        app.workspace_scans_in_flight.clear();
        app.handle_event(crate::event::AppEvent::Term(
            ratatui::crossterm::event::Event::FocusGained,
        ));
        assert!(app.workspace_scans_in_flight.contains(&id));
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
        app.workspace_scans_in_flight.clear();
        app.worktree_scans_in_flight.clear();
        app.handle_event(crate::event::AppEvent::FsLost(None));
        assert!(app.workspace_scans_in_flight.contains(&id));
        assert!(!app.worktree_scans_in_flight.is_empty());
    }

    /// A file written in a workspace's root costs nothing; a folder coming or
    /// going rescans the workspace.
    #[tokio::test]
    async fn only_folders_in_a_workspace_root_rescan_it() {
        let (_dir, mut app, id, root) = with_workspace();
        std::fs::write(root.join("build.log"), "x").unwrap();
        app.workspace_scans_in_flight.clear();
        app.fold_fs(vec![root.join("build.log")]);
        assert!(
            !app.workspace_scans_in_flight.contains(&id),
            "a file rescanned"
        );
        std::fs::create_dir(root.join("infra")).unwrap();
        app.fold_fs(vec![root.join("infra")]);
        assert!(app.workspace_scans_in_flight.contains(&id));
        // A removed entry rescans only if it was known to be a folder: a
        // listed repository, say — not a temp file renamed away.
        app.workspace_scans_in_flight.clear();
        app.fold_fs(vec![root.join("tmp-123")]);
        assert!(
            !app.workspace_scans_in_flight.contains(&id),
            "a gone file rescanned"
        );
        std::fs::remove_dir_all(root.join("api")).unwrap();
        app.fold_fs(vec![root.join("api")]);
        assert!(
            app.workspace_scans_in_flight.contains(&id),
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
