//! What the detail pane shows: loading it for a new selection, and folding the
//! header and the issues in as they arrive.

#[cfg(test)]
use super::detail;
use super::{App, DetailItem, ISSUE_LIMIT, SESSION_LIMIT, ScrollbarGeom};
use crate::event::{AppEvent, DetailMeta};
use crate::models::{GitHubIssue, Worktree};
use crate::services::{claude_session, git, github};
use crate::ui::widgets::TextInput;
use uuid::Uuid;

/// The detail pane as it is on screen: the cursor, the scroll position and
/// what the last frame drew.
#[derive(Debug)]
pub struct Pane {
    /// Which of the pane's items the cursor is on.
    pub index: usize,
    /// First visible line.
    pub scroll: u16,
    /// Set when the cursor moves by keyboard, so the next frame scrolls the
    /// focused control back into view. The wheel and the scrollbar deliberately
    /// do not set it.
    pub follow_focus: bool,
    /// The scrollbar as the last frame drew it, or `None` when the content fits.
    pub scrollbar: Option<ScrollbarGeom>,
    /// Rows between the top of the thumb and where the pointer grabbed it, held
    /// for the duration of a drag so the thumb does not jump under the cursor.
    pub(super) scroll_drag: Option<u16>,
    /// The detail items as the last frame drew them, each with whether it was
    /// enabled. Activation — a click or Enter — resolves against this snapshot
    /// rather than re-deriving the list, because a background event drained in
    /// the same batch (issues finishing, sessions landing) can grow or shrink
    /// the live list before the click is handled, silently remapping the index
    /// the user aimed at onto a different control. The snapshot is what was on
    /// screen, which is what the user acted on.
    pub drawn: Vec<(DetailItem, bool)>,
}

impl Default for Pane {
    fn default() -> Self {
        Self {
            index: 0,
            scroll: 0,
            follow_focus: true,
            scrollbar: None,
            scroll_drag: None,
            drawn: Vec::new(),
        }
    }
}

impl Pane {
    /// A new selection starts at the top; keeping the old offset would open
    /// the pane part-way down a different repository's content. And nothing of
    /// it is on screen yet: activating a control the previous pane drew
    /// against the new selection would act on the wrong thing entirely.
    fn back_to_top(&mut self) {
        self.index = 0;
        self.scroll = 0;
        self.follow_focus = true;
        self.drawn.clear();
    }
}

/// The selected worktree's rename fields.
#[derive(Debug, Default)]
pub struct RenameFields {
    pub name: TextInput,
    pub branch: TextInput,
    /// Worktree the fields belong to, so a selection change reseeds them.
    /// `None` makes the next reload do it.
    pub(super) target: Option<Uuid>,
}

impl RenameFields {
    pub(super) fn seed(&mut self, worktree: &Worktree) {
        self.target = Some(worktree.id);
        self.name = TextInput::new(worktree.name.clone());
        self.branch = TextInput::new(worktree.branch.clone());
    }
}

impl App {
    /// The list of focusable items the detail pane would render right now.
    ///
    /// Derived from the same [`detail::content`] walk the renderer draws, so
    /// item N here is control N on screen by construction. The running app
    /// acts on the [`App::pane.drawn`] snapshot instead; this live view
    /// exists for the tests that assert on pane structure.
    #[cfg(test)]
    pub fn detail_items(&self) -> Vec<DetailItem> {
        detail::items(&detail::content(self))
    }

    /// Reload everything the detail pane shows for the current selection.
    pub fn reload_detail(&mut self) {
        self.pane.back_to_top();
        self.sessions = None;
        self.issues = None;
        // A create-from-issue flow belongs to the selection that started it.
        self.pending_issue = None;
        // So does what a workspace pane worked out about its sessions — even
        // when the new selection is nothing at all.
        self.workspace_root = None;
        self.missing_homes.clear();

        let Some(path) = self.state.selected_path() else {
            self.meta = DetailMeta::default();
            return;
        };
        let is_repository = self.state.selection.is_repository();
        let is_workspace = self.state.selection.is_workspace();

        // Reset the rename fields whenever the selected worktree changes.
        if let Some((_repo, worktree)) = self.state.selected_worktree() {
            if self.rename.target != Some(worktree.id) {
                self.rename.seed(worktree);
            }
        } else {
            self.rename.target = None;
        }

        self.meta = DetailMeta {
            path: path.clone(),
            path_exists: crate::util::path_exists(&path),
            ..DetailMeta::default()
        };

        self.workspace_root = is_workspace.then(|| crate::state::resolve(&path));
        self.refresh_workspace_labels();
        if is_workspace {
            // No git header for a workspace: asking git about a plain folder
            // would answer for whatever repository happens to contain it.
            self.sessions = claude_session::peek_sessions_tree(&path, SESSION_LIMIT);
            self.note_missing_homes();
            self.sort_visible_sessions();
            self.scans.cards.clear();
            self.scan_sessions(&path);
            self.request_live_scan();
            self.watch_sync();
            return;
        }

        let tx = self.tx.clone();
        let meta_path = path.clone();
        tokio::spawn(async move {
            let mut meta = DetailMeta {
                path: meta_path.clone(),
                path_exists: crate::util::path_exists(&meta_path),
                ..DetailMeta::default()
            };
            // Three independent subprocesses; run them concurrently so the
            // header appears after one git round-trip rather than three. The
            // branch answer goes unused for a worktree, which costs one spawn
            // and saves a second await chain.
            let (branch, commit, has_remote) = tokio::join!(
                git::get_current_branch(&meta_path),
                git::get_latest_commit(&meta_path),
                git::has_remote_tracking(&meta_path),
            );
            if is_repository {
                meta.branch = branch.ok();
            }
            if let Ok(commit) = commit {
                meta.commit_hash = Some(commit.short_hash);
                meta.commit_time = Some(commit.timestamp);
                meta.has_remote = has_remote.unwrap_or(false);
            }
            tx.send(AppEvent::Meta(Box::new(meta)));
        });

        // Cache-first: what was shown for this selection before renders again
        // synchronously, and the fresh scan lands behind it. The alternative —
        // dropping to "Loading…" on every switch with a warm cache in hand —
        // is the flash issue #29 is about.
        self.sessions = claude_session::peek_sessions(&path, SESSION_LIMIT);
        // The cache holds plain recency order; the pane shows pins first.
        self.sort_visible_sessions();
        // A new selection has nothing of the old one's refreshes to wait for.
        self.scans.cards.clear();
        self.scan_sessions(&path);
        self.request_live_scan();
        // The selected pane's session folders are watched.
        self.watch_sync();

        if is_repository {
            match github::peek_issues(&path) {
                // Fresh enough to stand on its own; the 300s tick refreshes.
                Some((issues, true)) => self.issues = Some(issues),
                // Stale content beats a spinner: render it and refresh behind.
                Some((issues, false)) => {
                    self.issues = Some(issues);
                    self.fetch_issues();
                }
                None => self.fetch_issues(),
            }
        }
    }

    pub(super) fn fetch_issues(&mut self) {
        let Some(repo) = self.state.selected_repository() else {
            return;
        };
        let path = repo.source_path.clone();
        // One fetch per path at a time — each one is a chain of gh
        // subprocesses and possibly a network call for an identical result.
        if !self.scans.issues.insert(path.clone()) {
            return;
        }
        let tx = self.tx.clone();
        tokio::spawn(async move {
            let issues = github::list_issues(&path, ISSUE_LIMIT).await;
            tx.send(AppEvent::Issues { path, issues });
        });
    }

    /// Whether the issue-refresh spinner — the only consumer of
    /// `spinner_index` — is on screen this frame.
    pub(super) fn issue_spinner_visible(&self) -> bool {
        self.modals.is_empty() && self.state.selection.is_repository() && self.issues.is_none()
    }

    pub(super) fn fold_issues(&mut self, path: String, issues: Vec<GitHubIssue>) {
        self.scans.issues.remove(&path);
        if self.state.selection.is_repository()
            && Some(path.as_str())
                == self
                    .state
                    .selected_repository()
                    .map(|r| r.source_path.as_str())
        {
            self.issues = Some(issues);
        }
    }

    pub(super) fn fold_meta(&mut self, meta: DetailMeta) {
        if meta.path == self.meta.path {
            self.meta = meta;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::app::test_support::{app_with_fixture, key};
    use ratatui::crossterm::event::KeyCode;

    #[tokio::test]
    async fn a_warm_cache_renders_issues_without_a_loading_flash() {
        let (_dir, mut app) = app_with_fixture();
        let path = app
            .state
            .selected_repository()
            .expect("repo selected")
            .source_path
            .clone();
        let issue: crate::models::GitHubIssue = serde_json::from_str(
            r#"{"number":9,"title":"Cached","state":"OPEN","url":"https://x/9",
                "createdAt":"2026-08-01T10:00:00Z","updatedAt":"2026-08-01T10:00:00Z",
                "author":{"login":"me"},"assignees":[],"labels":[]}"#,
        )
        .expect("issue json");
        crate::services::github::seed_cache_for_test(&path, vec![issue], chrono::Utc::now());

        // Leave the repository and come back: the second visit must render
        // from cache synchronously, not drop to the Loading state (#29).
        app.handle_key(key(KeyCode::Down));
        app.handle_key(key(KeyCode::Up));
        let issues = app
            .issues
            .as_ref()
            .expect("no Loading flash on a warm cache");
        assert_eq!(issues[0].number, 9);
    }

    #[tokio::test]
    async fn stale_results_for_a_previous_selection_are_ignored() {
        let (_dir, mut app) = app_with_fixture();
        app.meta.path = "/current".into();

        app.handle_event(AppEvent::Sessions {
            path: "/stale".into(),
            sessions: Some(vec![]),
        });
        assert!(app.sessions.is_none(), "a late result must not land");

        app.handle_event(AppEvent::Sessions {
            path: "/current".into(),
            sessions: Some(vec![]),
        });
        assert!(app.sessions.is_some());
    }
}
