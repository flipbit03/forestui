//! Worktrees against git: the scans, the epochs that make an overtaken scan
//! stale, and the folds of every create, rename and removal.

use super::App;
use crate::event::{AppEvent, Severity};
use crate::modal::Modal;
use crate::models::Worktree;
use crate::services::git;
use std::collections::{HashMap, HashSet};
use uuid::Uuid;

/// The changes forestui itself is making to worktrees, and the count of the
/// ones already folded: what a `git worktree list` answer has to be held
/// against before it may change anything.
#[derive(Debug, Default)]
pub(super) struct WorktreeChanges {
    /// Per-repository mutation counter; see [`AppEvent::WorktreesScanned`].
    /// Missing means 0 — repositories only enter the map once something about
    /// their worktrees changes.
    epochs: HashMap<Uuid, u64>,
    /// Creates still running, per repository. Their scans wait (deferred in
    /// `App::scans`) until the create has folded.
    creates: HashMap<Uuid, usize>,
    /// Worktrees with a directory or branch rename running. A listing may
    /// describe the half-done rename.
    renames: HashSet<Uuid>,
    /// Worktrees with a removal running in the background. Guards duplicate
    /// removals, disables the Delete control, and holds quit until the results
    /// are folded (an orphaned git child would remove the tree on disk after
    /// the config was last saved).
    removals: HashSet<Uuid>,
}

impl WorktreeChanges {
    fn epoch(&self, repo_id: Uuid) -> u64 {
        self.epochs.get(&repo_id).copied().unwrap_or(0)
    }

    fn bump_epoch(&mut self, repo_id: Uuid) {
        let counter = self.epochs.entry(repo_id).or_insert(0);
        *counter = counter.wrapping_add(1);
    }

    pub fn begin_create(&mut self, repo_id: Uuid) {
        *self.creates.entry(repo_id).or_insert(0) += 1;
    }

    fn is_creating(&self, repo_id: &Uuid) -> bool {
        self.creates.contains_key(repo_id)
    }

    /// One create ended. `true` when it was the repository's last one.
    fn end_create(&mut self, repo_id: Uuid) -> bool {
        let Some(count) = self.creates.get_mut(&repo_id) else {
            return false;
        };
        *count = count.saturating_sub(1);
        if *count > 0 {
            return false;
        }
        self.creates.remove(&repo_id);
        true
    }

    pub fn begin_rename(&mut self, worktree_id: Uuid) {
        self.renames.insert(worktree_id);
    }

    pub fn end_rename(&mut self, worktree_id: &Uuid) {
        self.renames.remove(worktree_id);
    }

    /// `false` when the worktree is already being removed.
    pub fn begin_removal(&mut self, worktree_id: Uuid) -> bool {
        self.removals.insert(worktree_id)
    }

    fn end_removal(&mut self, worktree_id: &Uuid) {
        self.removals.remove(worktree_id);
    }

    pub fn is_removing(&self, worktree_id: &Uuid) -> bool {
        self.removals.contains(worktree_id)
    }

    pub fn any_removing(&self) -> bool {
        !self.removals.is_empty()
    }

    /// Worktrees a listing must not judge: a rename or removal of them is
    /// still running.
    fn in_flight(&self) -> HashSet<Uuid> {
        self.removals.union(&self.renames).copied().collect()
    }
}

impl App {
    /// Reconcile every repository against `git worktree list`. One cheap git
    /// subprocess per repository: startup, focus return, `r`, and whenever a
    /// repository's git admin folder changes (`app/watch.rs`).
    pub(super) fn scan_all_worktrees(&mut self) {
        let ids: Vec<Uuid> = self.state.repositories().iter().map(|r| r.id).collect();
        for id in ids {
            self.scan_worktrees(id);
        }
    }

    /// Kick a background `git worktree list` for one repository. The listing
    /// comes back as [`AppEvent::WorktreesScanned`] and is reconciled against
    /// the config on the main loop — never here, where state may move while
    /// git runs.
    pub(super) fn scan_worktrees(&mut self, repo_id: Uuid) {
        let Some(repo) = self.state.find_repository(repo_id) else {
            return;
        };
        if self.worktrees.is_creating(&repo_id) {
            self.scans.worktrees.defer(&repo_id);
            return;
        }
        if !self.scans.worktrees.request(&repo_id) {
            return;
        }
        let source = repo.source_path.clone();
        let epoch = self.worktree_epoch(repo_id);
        let tx = self.tx.clone();
        tokio::spawn(async move {
            let listed = git::list_worktrees(&source).await.ok();
            tx.send(AppEvent::WorktreesScanned {
                repo_id,
                epoch,
                listed,
            });
        });
    }

    pub(super) fn worktree_epoch(&self, repo_id: Uuid) -> u64 {
        self.worktrees.epoch(repo_id)
    }

    /// Record that a repository's worktrees changed, so any scan spawned
    /// before this moment is folded as stale rather than reconciled.
    pub(super) fn bump_worktree_epoch(&mut self, repo_id: Uuid) {
        self.worktrees.bump_epoch(repo_id);
    }

    /// Bump the epoch of whichever repository owns a worktree, for the folds
    /// that arrive keyed by worktree alone.
    fn bump_worktree_epoch_for(&mut self, worktree_id: Uuid) {
        if let Some((repo, _)) = self.state.find_worktree(worktree_id) {
            let repo_id = repo.id;
            self.bump_worktree_epoch(repo_id);
        }
    }

    /// Fold a finished removal attempt. State changes only here — the confirm
    /// handler just spawns git, so a dirty refusal arrives with the entry (and
    /// the user's uncommitted work) fully intact.
    pub(super) fn on_worktree_remove_result(
        &mut self,
        worktree_id: Uuid,
        outcome: Result<git::RemoveOutcome, String>,
    ) {
        self.worktrees.end_removal(&worktree_id);
        // A quit that waited on this removal can go through now.
        if self.quit_pending && !self.worktrees.any_removing() {
            self.should_quit = true;
        }
        // The entry may have been removed by other means while git ran.
        let Some((_, worktree)) = self.state.find_worktree(worktree_id) else {
            return;
        };
        let name = worktree.name.clone();
        match outcome {
            Ok(git::RemoveOutcome::Removed) => {
                self.bump_worktree_epoch_for(worktree_id);
                self.state.remove_worktree(worktree_id);
                self.refresh_sidebar_and_detail();
                self.report_save_error();
            }
            Ok(git::RemoveOutcome::Dirty(summary)) => {
                // The name is capped so the summary — the one thing the user
                // needs before confirming — never clips off the dialog edge.
                let display = crate::util::truncate(&name, 40);
                self.modals.push(Modal::Confirm(
                    crate::modal::ConfirmModal::new(
                        "Uncommitted Changes",
                        format!(
                            "'{display}' has uncommitted changes:\n{summary}\nDeleting will discard them permanently."
                        ),
                        crate::modal::ConfirmAction::ForceDeleteWorktree(worktree_id),
                    )
                    // Pushed by a background event, not a user action — a
                    // keystroke already in the queue must not confirm it.
                    .with_arm_delay(),
                ));
            }
            Err(error) => {
                self.notify(
                    format!("Could not delete '{name}': {error}"),
                    Severity::Error,
                );
            }
        }
    }

    pub(super) fn fold_worktree_create_ended(&mut self, repo_id: Uuid) {
        // A scan the create held back runs now, after the create's own entry
        // (and its epoch bump) landed.
        if self.worktrees.end_create(repo_id) && self.scans.worktrees.take_owed(&repo_id) {
            self.scan_worktrees(repo_id);
        }
    }

    pub(super) fn fold_worktree_added(&mut self, repo_id: Uuid, worktree: Worktree) {
        // The repository can be removed while git runs; dropping the
        // result beats resurrecting an entry nothing owns.
        if self.state.find_repository(repo_id).is_none() {
            return;
        }
        let worktree_id = worktree.id;
        let name = worktree.name.clone();
        self.bump_worktree_epoch(repo_id);
        self.state.add_worktree(repo_id, worktree);
        // Selecting a row a collapsed repository (or its workspace)
        // hides would leave the cursor pointing at nothing, so the
        // folds open to reveal what the user just created.
        self.collapsed.remove(&repo_id);
        if let Some(workspace) = self
            .state
            .find_repository(repo_id)
            .and_then(|repo| self.state.workspace_of(repo))
        {
            let workspace = workspace.id;
            self.collapsed.remove(&workspace);
        }
        self.state.select_worktree(repo_id, worktree_id);
        self.refresh_sidebar_and_detail();
        // Announced here rather than from the task, so a result that
        // was dropped above never produces a success toast for a
        // worktree that is not in the config — and `notify_saved`
        // extends that to a write that was attempted and failed.
        self.notify_saved(format!("Created worktree '{name}'"));
    }

    pub(super) fn fold_worktrees_scanned(
        &mut self,
        repo_id: Uuid,
        epoch: u64,
        listed: Option<Vec<git::WorktreeInfo>>,
    ) {
        // Release the guard even for a result the checks below drop.
        let owed = self.scans.worktrees.finish(&repo_id);
        // A listing that lands while forestui is creating a worktree
        // in this repository may show the half-made tree: drop it and
        // list again once the create has folded. That covers a scan
        // that was already running when the create began, which the
        // hold in `scan_worktrees` cannot.
        if self.worktrees.is_creating(&repo_id) {
            self.scans.worktrees.defer(&repo_id);
            return;
        }
        // Something changed while git ran: list once more. The epoch
        // check below still decides what this listing may change.
        if owed {
            self.scan_worktrees(repo_id);
        }
        // A failed listing keeps state as-is: "could not list" must
        // never read as "there are none" and prune the whole tree.
        let Some(listed) = listed else { return };
        // A repository whose git folder could not be found before (an
        // unmounted drive at startup) is listable now: watch it.
        if !self.watch.git_common.contains_key(&repo_id) {
            self.resolve_git_common_dirs();
        }
        // The repository can be removed while git runs.
        if self.state.find_repository(repo_id).is_none() {
            return;
        }
        // A create, remove, or rename folded while git ran: the
        // listing describes a state the config has moved past, and
        // reconciling against it would revert the newer change (a
        // renamed branch back to its old name, most visibly).
        if epoch != self.worktree_epoch(repo_id) {
            return;
        }
        // Mutations still in flight are not the listing's to judge
        // either way; their own fold lands the truth.
        let protected = self.worktrees.in_flight();
        let selected = self.state.selection;
        let Some(outcome) = self.state.reconcile_worktrees(repo_id, &listed, &protected) else {
            return;
        };
        self.redraw = true;
        // Changed worktrees are *sidebar rows*; no detail pane shows
        // them, so the pane is left alone — reloading it would reset
        // the scroll of whatever the user is reading, twice a minute.
        self.refresh_sidebar();
        // …unless the reconcile disturbed the selection itself. A
        // pruned selection reloads the pane outright. A branch that
        // drifted on the selected worktree reseeds only the rename
        // inputs — Enter would otherwise rename the branch straight
        // back to the stale value they still show — but must not
        // reload the pane: the path is unchanged, so its sessions and
        // scroll position are not stale, and a full reload on every
        // external `git checkout` would yank them out from under the
        // reader twice a minute.
        // A selected workspace lists the sessions of its repositories'
        // worktrees too (issue #74 R7): one coming or going changes
        // which folders its list reads and the watch covers.
        let in_selected_workspace = selected.workspace_id().is_some_and(|workspace| {
            self.state
                .find_repository(repo_id)
                .and_then(|repo| self.state.workspace_of(repo))
                .is_some_and(|w| w.id == workspace)
        });
        if in_selected_workspace
            && (!outcome.added.is_empty() || !outcome.removed.is_empty())
            && let Some(path) = self.state.selected_path()
        {
            self.refresh_workspace_labels();
            self.scan_sessions(&path);
            self.watch_sync();
        }
        if self.state.selection != selected {
            self.rename.target = None;
            self.reload_detail();
        } else if selected
            .worktree_id()
            .is_some_and(|id| outcome.branch_updated.contains(&id))
            && let Some((_, worktree)) = self.state.selected_worktree()
        {
            self.rename.seed(worktree);
        }
        let mut parts: Vec<String> = Vec::new();
        match outcome.added.as_slice() {
            [] => {}
            [name] => parts.push(format!("Detected worktree '{name}'")),
            added => parts.push(format!("Detected {} worktrees", added.len())),
        }
        match outcome.removed.as_slice() {
            [] => {}
            [name] => parts.push(format!("Worktree '{name}' was removed outside forestui")),
            removed => parts.push(format!(
                "{} worktrees were removed outside forestui",
                removed.len()
            )),
        }
        if parts.is_empty() {
            // A branch-only correction saved, but is not worth a toast.
            self.report_save_error();
        } else {
            self.notify_saved(parts.join("; "));
        }
    }

    pub(super) fn fold_worktree_renamed(&mut self, worktree_id: Uuid, name: String, path: String) {
        self.worktrees.end_rename(&worktree_id);
        self.bump_worktree_epoch_for(worktree_id);
        self.state.update_worktree(worktree_id, |worktree| {
            worktree.name = name;
            worktree.path = path;
        });
        // The rename fields are only re-seeded when the *target*
        // changes, so without this they keep whatever the pane last
        // showed — the pre-rename name, if the user navigated away and
        // back while the task ran. Pressing Enter would then rename the
        // worktree straight back.
        self.rename.target = None;
        self.refresh_sidebar_and_detail();
        self.report_save_error();
    }

    pub(super) fn fold_worktree_branch_renamed(&mut self, worktree_id: Uuid, branch: String) {
        self.worktrees.end_rename(&worktree_id);
        self.bump_worktree_epoch_for(worktree_id);
        self.state
            .update_worktree(worktree_id, |worktree| worktree.branch = branch);
        self.rename.target = None;
        self.refresh_sidebar_and_detail();
        self.report_save_error();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::app::SidebarRow;
    use crate::app::test_support::{app_with_fixture, key, scan_listing, scanned};
    use crate::state::AppState;
    use ratatui::crossterm::event::KeyCode;

    #[tokio::test]
    async fn a_completed_rename_resyncs_the_field_it_renamed() {
        let (_dir, mut app) = app_with_fixture();
        // Select the first worktree, which seeds the rename fields from it.
        app.handle_key(key(KeyCode::Down));
        let worktree_id = app.state.selection.worktree_id().expect("a worktree");
        let old_name = app.rename.name.value().to_string();

        // The rename runs off the event loop now, and the user is free to move
        // around while it does. Coming back re-seeds the field from the state
        // as it still is — the old name.
        app.handle_key(key(KeyCode::Down));
        app.handle_key(key(KeyCode::Up));
        assert_eq!(app.rename.name.value(), old_name);

        // Now the task lands.
        app.handle_event(AppEvent::WorktreeRenamed {
            worktree_id,
            name: "renamed".into(),
            path: "/tmp/renamed".into(),
        });

        assert_eq!(
            app.rename.name.value(),
            "renamed",
            "the field still holds the pre-rename name; pressing Enter would rename it back"
        );
    }

    #[tokio::test]
    async fn a_dirty_worktree_gets_a_second_confirmation() {
        let (_dir, mut app) = app_with_fixture();
        app.handle_key(key(KeyCode::Down));
        let worktree_id = app
            .state
            .selection
            .worktree_id()
            .expect("worktree selected");

        app.handle_event(AppEvent::WorktreeRemoveResult {
            worktree_id,
            outcome: Ok(git::RemoveOutcome::Dirty("2 modified, 1 untracked".into())),
        });

        let Some(Modal::Confirm(confirm)) = app.modals.last() else {
            panic!("expected the second confirmation");
        };
        assert!(confirm.message.contains("2 modified, 1 untracked"));
        assert_eq!(confirm.action.confirm_label(), "Delete anyway");
        assert!(matches!(
            confirm.action,
            crate::modal::ConfirmAction::ForceDeleteWorktree(id) if id == worktree_id
        ));
        // Nothing destroyed, nothing dropped from state.
        assert!(app.state.find_worktree(worktree_id).is_some());

        // Pushed by a background event: a keystroke already in flight when the
        // modal appeared must not confirm it.
        app.handle_key(key(KeyCode::Char('y')));
        assert!(
            matches!(app.modals.last(), Some(Modal::Confirm(_))),
            "an unarmed confirm must swallow the stale 'y'"
        );

        if let Some(Modal::Confirm(confirm)) = app.modals.last_mut() {
            confirm.disarm();
        }
        app.handle_key(key(KeyCode::Char('y')));
        assert!(app.modals.is_empty());
        // The forced removal is now in flight; the entry waits for the fold.
        assert!(app.worktrees.is_removing(&worktree_id));
        assert!(app.state.find_worktree(worktree_id).is_some());
    }

    #[tokio::test]
    async fn a_failed_removal_keeps_the_entry_and_reports() {
        let (_dir, mut app) = app_with_fixture();
        app.handle_key(key(KeyCode::Down));
        let worktree_id = app
            .state
            .selection
            .worktree_id()
            .expect("worktree selected");

        app.handle_event(AppEvent::WorktreeRemoveResult {
            worktree_id,
            outcome: Err("worktree is locked".into()),
        });

        assert!(app.state.find_worktree(worktree_id).is_some());
        assert_eq!(app.notifications.len(), 1);
        assert!(app.notifications[0].text.contains("worktree is locked"));
    }

    #[tokio::test]
    async fn delete_is_ignored_while_a_removal_is_in_flight() {
        let (_dir, mut app) = app_with_fixture();
        app.handle_key(key(KeyCode::Down));
        let worktree_id = app
            .state
            .selection
            .worktree_id()
            .expect("worktree selected");

        app.worktrees.begin_removal(worktree_id);
        app.handle_key(key(KeyCode::Char('d')));
        assert!(
            app.modals.is_empty(),
            "no duplicate confirm while the removal runs"
        );
    }

    #[tokio::test]
    async fn quit_waits_for_an_in_flight_removal() {
        let (_dir, mut app) = app_with_fixture();
        app.handle_key(key(KeyCode::Down));
        let worktree_id = app
            .state
            .selection
            .worktree_id()
            .expect("worktree selected");
        app.worktrees.begin_removal(worktree_id);

        app.handle_key(key(KeyCode::Char('q')));
        assert!(!app.should_quit, "quit must wait for the fold");
        assert!(app.quit_pending);

        app.handle_event(AppEvent::WorktreeRemoveResult {
            worktree_id,
            outcome: Ok(git::RemoveOutcome::Removed),
        });
        assert!(app.should_quit, "the fold releases the pending quit");
    }

    #[tokio::test]
    async fn a_second_quit_forces_out_past_an_in_flight_removal() {
        let (_dir, mut app) = app_with_fixture();
        app.handle_key(key(KeyCode::Down));
        let worktree_id = app
            .state
            .selection
            .worktree_id()
            .expect("worktree selected");
        app.worktrees.begin_removal(worktree_id);

        app.handle_key(key(KeyCode::Char('q')));
        assert!(!app.should_quit);
        app.handle_key(key(KeyCode::Char('q')));
        assert!(app.should_quit);
    }

    /// A finished background creation lands in state on the main loop — the
    /// single writer — and moves the selection onto the new worktree.
    #[tokio::test]
    async fn a_created_worktree_is_folded_into_state_and_selected() {
        let (_dir, mut app) = app_with_fixture();
        let repo_id = app.state.repositories()[0].id;
        // Collapsed on purpose: selecting a hidden row would leave the cursor
        // pointing at nothing, so the fold has to open to reveal the result.
        app.toggle_collapsed(0);
        assert!(app.collapsed.contains(&repo_id));
        let worktree = Worktree::new("fresh".into(), "feat/fresh".into(), "/tmp/fresh".into());
        let worktree_id = worktree.id;

        app.handle_event(AppEvent::WorktreeAdded {
            repo_id,
            worktree: Box::new(worktree),
        });

        assert!(app.state.find_worktree(worktree_id).is_some());
        assert_eq!(app.state.selection.worktree_id(), Some(worktree_id));
        assert!(!app.collapsed.contains(&repo_id), "the fold stayed shut");
        assert!(
            app.rows
                .iter()
                .any(|row| matches!(row, SidebarRow::Worktree { id, .. } if *id == worktree_id)),
            "the sidebar was not rebuilt"
        );
        assert_eq!(
            app.notifications.last().map(|n| n.text.as_str()),
            Some("Created worktree 'fresh'"),
            "the toast is announced by the fold, not the task"
        );
    }

    #[tokio::test]
    async fn a_worktree_that_could_not_be_saved_is_not_announced_as_created() {
        let (dir, mut app) = app_with_fixture();
        let repo_id = app.state.repositories()[0].id;

        // Make the config unwritable: the directory holding it denies writes, so
        // the atomic write cannot even stage its temp file.
        let mut perms = std::fs::metadata(dir.path()).unwrap().permissions();
        perms.set_readonly(true);
        std::fs::set_permissions(dir.path(), perms).unwrap();

        let worktree = Worktree::new("doomed".into(), "feat/doomed".into(), "/tmp/doomed".into());
        app.handle_event(AppEvent::WorktreeAdded {
            repo_id,
            worktree: Box::new(worktree),
        });

        let last = app.notifications.last().expect("a toast");
        assert_eq!(
            last.severity,
            Severity::Error,
            "a failed write was announced as a success: {}",
            last.text
        );
        assert!(
            last.text.starts_with("Could not save the config"),
            "unexpected toast: {}",
            last.text
        );

        // Let the tempdir clean itself up.
        let mut perms = std::fs::metadata(dir.path()).unwrap().permissions();
        #[allow(clippy::permissions_set_readonly_false)]
        perms.set_readonly(false);
        std::fs::set_permissions(dir.path(), perms).unwrap();
    }

    /// If the repository is removed while git runs, the late result is dropped
    /// rather than resurrected as an entry nothing owns.
    #[tokio::test]
    async fn a_worktree_for_a_removed_repository_is_dropped() {
        let (_dir, mut app) = app_with_fixture();
        let repo_id = app.state.repositories()[0].id;
        app.state.remove_repository(repo_id);
        let worktree = Worktree::new("late".into(), "feat/late".into(), "/tmp/late".into());
        let worktree_id = worktree.id;

        app.handle_event(AppEvent::WorktreeAdded {
            repo_id,
            worktree: Box::new(worktree),
        });

        assert!(app.state.find_worktree(worktree_id).is_none());
    }

    /// A scan delivers git's listing as one event; the fold adopts the
    /// worktrees the config has never seen, keeps every tracked one
    /// (archived included), and persists the result once.
    #[tokio::test]
    async fn scanned_worktrees_reconcile_into_state() {
        let (dir, mut app) = app_with_fixture();
        let repo_id = app.state.repositories()[0].id;
        let before = app.state.repositories()[0].worktrees.len();

        // A worktree created outside forestui — the directory must exist, or
        // the reconcile treats it as a prunable stub.
        let adhoc = dir.path().join("adhoc");
        std::fs::create_dir_all(&adhoc).unwrap();
        let listed = scan_listing(&app, &[(&adhoc, "feat/adhoc")]);

        let event = scanned(&app, repo_id, listed.clone());
        app.handle_event(event);

        let worktrees = &app.state.repositories()[0].worktrees;
        assert_eq!(worktrees.len(), before + 1);
        let adopted = worktrees.last().expect("the adopted worktree");
        assert_eq!(adopted.name, "adhoc");
        assert_eq!(adopted.branch, "feat/adhoc");
        assert!(
            worktrees.iter().any(|w| w.is_archived),
            "reconciling dropped the archived flag"
        );
        assert_eq!(app.state.selection.repository_id(), Some(repo_id));
        assert_eq!(app.state.selection.worktree_id(), None);

        // In memory is not enough: an adoption that never reaches the config
        // is gone on the next launch, and the fold is the only writer.
        let reloaded = AppState::load_from(dir.path().join(".forestui-config.json"));
        assert_eq!(
            reloaded.repositories()[0].worktrees.len(),
            before + 1,
            "the adoption was never persisted"
        );

        // The same listing again is a no-op, not a duplicate row.
        let event = scanned(&app, repo_id, listed.clone());
        app.handle_event(event);
        assert_eq!(app.state.repositories()[0].worktrees.len(), before + 1);

        // A result for a repository that has since been removed is dropped,
        // and a failed listing must not prune anything.
        let event = scanned(&app, Uuid::new_v4(), listed);
        app.handle_event(event);
        let epoch = app.worktree_epoch(repo_id);
        app.handle_event(AppEvent::WorktreesScanned {
            repo_id,
            epoch,
            listed: None,
        });
        assert_eq!(app.state.repositories()[0].worktrees.len(), before + 1);
    }

    /// A scan that no longer lists a tracked worktree prunes it — someone ran
    /// `git worktree remove` outside forestui — and when it was the worktree
    /// on screen, the selection falls back to its repository.
    #[tokio::test]
    async fn a_scan_prunes_worktrees_git_no_longer_lists() {
        let (dir, mut app) = app_with_fixture();
        let repo_id = app.state.repositories()[0].id;

        app.handle_key(key(KeyCode::Down));
        let selected = app.state.selection.worktree_id().expect("a worktree");

        let mut listed = scan_listing(&app, &[]);
        let removed_path = app
            .state
            .find_worktree(selected)
            .map(|(_, w)| w.path.clone())
            .expect("the selected worktree");
        listed.retain(|info| info.path != removed_path);

        let event = scanned(&app, repo_id, listed);
        app.handle_event(event);

        assert!(app.state.find_worktree(selected).is_none());
        assert_eq!(app.state.selection.repository_id(), Some(repo_id));
        assert_eq!(app.state.selection.worktree_id(), None);
        let reloaded = AppState::load_from(dir.path().join(".forestui-config.json"));
        assert!(
            reloaded
                .repositories()
                .iter()
                .flat_map(|r| &r.worktrees)
                .all(|w| w.path != removed_path),
            "the prune was never persisted"
        );
    }

    /// A listing spawned before a mutation folded describes a state the
    /// config has moved past; reconciling against it would revert the newer
    /// change, so it must fold as stale.
    #[tokio::test]
    async fn a_scan_older_than_a_mutation_is_discarded() {
        let (dir, mut app) = app_with_fixture();
        let repo_id = app.state.repositories()[0].id;

        // Captured now, delivered later: the listing predates the rename.
        let stale = scanned(&app, repo_id, scan_listing(&app, &[]));

        app.handle_key(key(KeyCode::Down));
        let worktree_id = app.state.selection.worktree_id().expect("a worktree");
        app.handle_event(AppEvent::WorktreeBranchRenamed {
            worktree_id,
            branch: "feat/renamed".into(),
        });

        app.handle_event(stale);
        assert_eq!(
            app.state
                .find_worktree(worktree_id)
                .map(|(_, w)| w.branch.as_str()),
            Some("feat/renamed"),
            "the stale listing reverted the rename"
        );
        let reloaded = AppState::load_from(dir.path().join(".forestui-config.json"));
        assert!(
            reloaded
                .repositories()
                .iter()
                .flat_map(|r| &r.worktrees)
                .any(|w| w.branch == "feat/renamed"),
            "the reverted branch was persisted"
        );
    }

    /// A worktree whose removal (or rename) is still in flight is not the
    /// listing's to judge: git may have already deleted the directory, but
    /// the removal's own fold owns both the state change and the toast.
    #[tokio::test]
    async fn a_scan_does_not_prune_a_worktree_with_a_removal_in_flight() {
        let (_dir, mut app) = app_with_fixture();
        let repo_id = app.state.repositories()[0].id;
        let worktree_id = app.state.repositories()[0].worktrees[0].id;
        app.worktrees.begin_removal(worktree_id);

        let mut listed = scan_listing(&app, &[]);
        let removed_path = app.state.repositories()[0].worktrees[0].path.clone();
        listed.retain(|info| info.path != removed_path);

        let event = scanned(&app, repo_id, listed);
        app.handle_event(event);
        assert!(
            app.state.find_worktree(worktree_id).is_some(),
            "the scan pruned an entry whose removal fold still owns it"
        );
    }

    /// A listing that lands during a create — even one started before it —
    /// is dropped and re-run once the create has folded.
    #[tokio::test]
    async fn a_scan_landing_during_a_create_waits_for_it() {
        let (_dir, mut app) = app_with_fixture();
        let repo_id = app.state.repositories()[0].id;
        let listed = scan_listing(&app, &[]);
        let names = |app: &App| -> Vec<String> {
            app.state.repositories()[0]
                .worktrees
                .iter()
                .map(|w| w.name.clone())
                .collect()
        };
        let before = names(&app);
        app.worktrees.begin_create(repo_id);
        app.handle_event(AppEvent::WorktreesScanned {
            repo_id,
            epoch: 0,
            listed: Some(listed),
        });
        assert_eq!(before, names(&app), "nothing folded during the create");
        assert!(app.scans.worktrees.is_owed(&repo_id), "re-queued");
    }

    /// The hold is released however the create task ends — a panic
    /// included — because the release is a drop guard.
    #[tokio::test]
    async fn a_create_that_panics_still_releases_its_hold() {
        let (_dir, mut app) = app_with_fixture();
        let repo_id = app.state.repositories()[0].id;
        let (tx, mut rx) = crate::event::test_channel();
        let task = tokio::spawn(async move {
            let _release = crate::app::actions::CreateEnded { tx, repo_id };
            panic!("the create task failed");
        });
        assert!(task.await.is_err(), "the task panicked");
        let event = rx.try_recv().expect("the guard sent its release");
        assert!(matches!(event, AppEvent::WorktreeCreateEnded { repo_id: id } if id == repo_id));
        app.worktrees.begin_create(repo_id);
        app.handle_event(event);
        assert!(!app.worktrees.is_creating(&repo_id));
    }

    /// While forestui creates a worktree, its repository's scans wait: git
    /// writes the admin folder before the checkout ends, and a scan could
    /// adopt the half-made tree under a name of its own. The held scan runs
    /// once the create has folded.
    #[tokio::test]
    async fn scans_wait_for_a_create_to_fold() {
        let (_dir, mut app) = app_with_fixture();
        let repo_id = app.state.repositories()[0].id;
        app.scans.worktrees.forget_running();
        app.worktrees.begin_create(repo_id);
        app.scan_worktrees(repo_id);
        assert!(!app.scans.worktrees.is_running(&repo_id), "held");
        assert!(app.scans.worktrees.is_owed(&repo_id), "and queued");
        app.handle_event(AppEvent::WorktreeCreateEnded { repo_id });
        assert!(!app.worktrees.is_creating(&repo_id));
        assert!(app.scans.worktrees.is_running(&repo_id), "runs after");
    }

    /// When a scan corrects the branch of the worktree on screen, the rename
    /// input must be reseeded — otherwise Enter renames the branch straight
    /// back to the stale value it still shows.
    #[tokio::test]
    async fn branch_drift_on_the_selected_worktree_reseeds_the_rename_input() {
        let (_dir, mut app) = app_with_fixture();
        let repo_id = app.state.repositories()[0].id;
        app.handle_key(key(KeyCode::Down));
        let worktree_id = app.state.selection.worktree_id().expect("a worktree");

        let mut listed = scan_listing(&app, &[]);
        let path = app
            .state
            .find_worktree(worktree_id)
            .map(|(_, w)| w.path.clone())
            .expect("the selected worktree");
        for info in &mut listed {
            if info.path == path {
                info.branch = Some("feat/drifted".into());
            }
        }

        // The pane's async content must survive: the path did not change, so
        // a full reload here would only reset the reader's scroll and drop
        // the sessions list back to Loading on every external checkout.
        app.sessions = Some(Vec::new());

        let event = scanned(&app, repo_id, listed);
        app.handle_event(event);
        assert_eq!(
            app.rename.branch.value(),
            "feat/drifted",
            "the rename input still shows the branch git no longer has"
        );
        assert!(
            app.sessions.is_some(),
            "a branch drift reloaded the whole pane"
        );
    }

    /// A branch rename that git refuses must leave no trace. The name used to
    /// be written and persisted before `git branch -m` ran, so a collision left
    /// the config and the sidebar naming a branch that does not exist.
    #[tokio::test]
    async fn a_branch_rename_lands_only_when_git_agrees() {
        let (dir, mut app) = app_with_fixture();
        app.handle_key(key(KeyCode::Down));
        let worktree_id = app.state.selection.worktree_id().expect("a worktree");
        let original = app
            .state
            .find_worktree(worktree_id)
            .map(|(_, w)| w.branch.clone())
            .expect("a branch");

        // What the failing path does: report, and fold nothing.
        app.handle_event(AppEvent::Notify(
            "Branch rename failed: already exists".into(),
            Severity::Error,
        ));
        assert_eq!(
            app.state.find_worktree(worktree_id).map(|(_, w)| &w.branch),
            Some(&original),
            "the branch was renamed in state before git ran"
        );

        // And the success path folds through the event.
        app.handle_event(AppEvent::WorktreeBranchRenamed {
            worktree_id,
            branch: "feat/accepted".into(),
        });
        assert_eq!(
            app.state
                .find_worktree(worktree_id)
                .map(|(_, w)| w.branch.as_str()),
            Some("feat/accepted")
        );
        let reloaded = AppState::load_from(dir.path().join(".forestui-config.json"));
        assert!(
            reloaded
                .repositories()
                .iter()
                .flat_map(|r| &r.worktrees)
                .any(|w| w.branch == "feat/accepted"),
            "the accepted rename was never persisted"
        );
    }

    #[tokio::test]
    async fn a_scan_that_lands_late_does_not_steal_the_selection() {
        let (dir, mut app) = app_with_fixture();
        let repo_id = app.state.repositories()[0].id;

        // The user moved on to a worktree while the scan was still running.
        app.handle_key(key(KeyCode::Down));
        let selected = app.state.selection.worktree_id().expect("a worktree");
        app.sessions = Some(Vec::new());

        let adhoc = dir.path().join("late-adhoc");
        std::fs::create_dir_all(&adhoc).unwrap();
        let listed = scan_listing(&app, &[(&adhoc, "feat/late")]);
        let event = scanned(&app, repo_id, listed);
        app.handle_event(event);

        assert_eq!(
            app.state.selection.worktree_id(),
            Some(selected),
            "the scan yanked the cursor back to the repository"
        );
        assert!(
            app.sessions.is_some(),
            "the pane the user was reading was reloaded out from under them"
        );
    }
}
