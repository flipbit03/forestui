//! What the detail pane shows: loading it for a new selection, and folding the
//! header and the issues in as they arrive.

use super::{App, ISSUE_LIMIT, SESSION_LIMIT};
#[cfg(test)]
use super::{DetailItem, detail};
use crate::event::{AppEvent, DetailMeta};
use crate::models::GitHubIssue;
use crate::services::{claude_session, git, github};
use crate::ui::widgets::TextInput;

impl App {
    /// The list of focusable items the detail pane would render right now.
    ///
    /// Derived from the same [`detail::content`] walk the renderer draws, so
    /// item N here is control N on screen by construction. The running app
    /// acts on the [`App::drawn_items`] snapshot instead; this live view
    /// exists for the tests that assert on pane structure.
    #[cfg(test)]
    pub fn detail_items(&self) -> Vec<DetailItem> {
        detail::items(&detail::content(self))
    }

    /// Reload everything the detail pane shows for the current selection.
    pub fn reload_detail(&mut self) {
        self.detail_index = 0;
        // A new selection starts at the top; keeping the old offset would open
        // the pane part-way down a different repository's content.
        self.detail_scroll = 0;
        self.detail_follow_focus = true;
        self.sessions = None;
        self.issues = None;
        // Nothing of the new selection is on screen yet, and activating a
        // control from the previous pane against the new selection would act
        // on the wrong thing entirely.
        self.drawn_items.clear();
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
            if self.rename_target != Some(worktree.id) {
                self.rename_target = Some(worktree.id);
                self.name_input = TextInput::new(worktree.name.clone());
                self.branch_input = TextInput::new(worktree.branch.clone());
            }
        } else {
            self.rename_target = None;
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
            self.sessions_refreshing.clear();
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
        self.sessions_refreshing.clear();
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
        if !self.issues_in_flight.insert(path.clone()) {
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
        self.issues_in_flight.remove(&path);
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
