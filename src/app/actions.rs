//! Actions and the flows behind them: running a control, folding modal
//! results into state, and the git/tmux work they spawn.
//!
//! Anything that may take time runs in a `tokio::spawn` with a cloned
//! `EventTx`; results come back as events, and only the main loop ever
//! writes the state file.

use super::{Action, App, Field};
use crate::event::Severity;
use crate::event::{AppEvent, BranchTarget, EventTx};
use crate::modal::{
    AddWorktreeModal, ConfirmAction, ConfirmModal, CreateFromIssueModal, Modal, ModalEffect,
    ModalResult,
};
use crate::modal::{IntegrationAction, ModalOutcome};
use crate::models::{CustomClaudeButton, Repository, Worktree};
use crate::services::{claude_session, git, github, settings as settings_service, tmux};
use std::path::{Path, PathBuf};
use uuid::Uuid;

/// Gather the branch and remote lists and deliver them to `target`.
///
/// The one implementation behind both the initial modal open and the
/// refetch-after-fetch inside it — what a branch load returns must not depend
/// on which of the two paths asked for it.
async fn load_branches(tx: EventTx, path: String, repo_id: Uuid, target: BranchTarget) {
    let branches = git::list_branches(&path).await.unwrap_or_default();
    let remotes = git::list_remotes(&path).await.unwrap_or_default();
    let current_branch = git::get_current_branch(&path)
        .await
        .unwrap_or_else(|_| "main".to_string());
    tx.send(AppEvent::Branches {
        repo_id,
        branches,
        remotes,
        current_branch,
        target,
    });
}

impl App {
    pub(super) fn fold_fetch_failed(&mut self, error: String) {
        if let Some(Modal::CreateFromIssue(modal)) = self.modals.last_mut() {
            modal.fetch_failed();
        }
        self.notify(format!("Fetch failed: {error}"), Severity::Error);
    }

    // ------------------------------------------------------------------- modals

    pub(super) fn handle_modal_key(&mut self, key: ratatui::crossterm::event::KeyEvent) {
        let Some(modal) = self.modals.last_mut() else {
            return;
        };
        match modal.handle_key(key) {
            ModalOutcome::None => {}
            ModalOutcome::Close => {
                let closed = self.modals.pop();
                // The integration dialog installs and removes the plugin, so
                // the Settings section that opened it has to re-read the status
                // it snapshotted — including on Esc, which reports nothing.
                if matches!(closed, Some(Modal::ClaudeIntegration(_)))
                    && let Some(Modal::Settings(parent)) = self.modals.last_mut()
                {
                    parent.integration_status = crate::services::claude_plugin::status();
                }
            }
            ModalOutcome::Push(child) => self.modals.push(*child),
            ModalOutcome::Effect(effect) => self.run_modal_effect(effect),
            ModalOutcome::Submit(result) => {
                self.modals.pop();
                if let Some(parent) = self.modals.last_mut() {
                    parent.receive_child(&result);
                }
                self.apply_modal_result(result);
            }
        }
    }

    /// Install, upgrade, overwrite or remove the plugin, then leave the dialog
    /// showing what happened.
    ///
    /// Synchronous on purpose: this writes three small files inside the user's
    /// own config directory, and a dialog that reported "Installed" from a
    /// background task could just as easily report it before the write landed.
    fn run_claude_plugin_action(&mut self, action: IntegrationAction) {
        use crate::services::claude_plugin;

        let outcome = match action {
            IntegrationAction::Install | IntegrationAction::Upgrade => {
                claude_plugin::install(false)
                    .map(|()| "Sessions started from now on are named after their tab.".to_string())
            }
            // Reinstall writes the same bytes back; overwrite is the only path
            // that discards a hand edit, and it is only reachable from a dialog
            // whose button says so.
            IntegrationAction::Reinstall => {
                claude_plugin::install(false).map(|()| "Shipped files rewritten.".to_string())
            }
            IntegrationAction::Overwrite => {
                claude_plugin::install(true).map(|()| "Local edits replaced.".to_string())
            }
            IntegrationAction::Uninstall => claude_plugin::uninstall()
                .map(|()| "Removed. Sessions already running keep their names.".to_string()),
            IntegrationAction::Close => return,
        };

        // An uninstall is the user saying "not wanted": remembered, so the
        // automatic install never puts it back. Installing by hand undoes it.
        if outcome.is_ok() {
            self.set_plugin_opted_out(matches!(action, IntegrationAction::Uninstall));
        }
        let message = match outcome {
            Ok(done) => {
                self.notify(done.clone(), Severity::Information);
                done
            }
            Err(error) => {
                self.notify(error.clone(), Severity::Error);
                error
            }
        };
        if let Some(Modal::ClaudeIntegration(modal)) = self.modals.last_mut() {
            modal.refresh(message);
        }
    }

    /// Record the integration opt-out on disk and in any open Settings
    /// dialog's "automatic install" line.
    fn set_plugin_opted_out(&mut self, opted_out: bool) {
        for modal in &mut self.modals {
            if let Modal::Settings(settings) = modal {
                settings.claude_plugin_opted_out = opted_out;
            }
        }
        // Unit tests must never touch the real config folder.
        if cfg!(test) {
            return;
        }
        if let Err(error) = crate::services::claude_plugin::set_opted_out(opted_out) {
            self.notify(
                format!("Could not record the integration choice: {error}"),
                Severity::Error,
            );
        }
    }

    fn run_modal_effect(&mut self, effect: ModalEffect) {
        match effect {
            ModalEffect::ClaudePlugin(action) => self.run_claude_plugin_action(action),
            ModalEffect::Fetch(repo_path) => {
                let repo_id = self.state.selection.repository_id().unwrap_or_default();
                let tx = self.tx.clone();
                tokio::spawn(async move {
                    if let Err(error) = git::fetch(&repo_path).await {
                        tx.send(AppEvent::FetchFailed(error.to_string()));
                        return;
                    }
                    load_branches(tx, repo_path, repo_id, BranchTarget::RefetchOpenModal).await;
                });
            }
        }
    }

    fn apply_modal_result(&mut self, result: ModalResult) {
        match result {
            ModalResult::RepositoryAdded { path } => self.add_repository(path),
            ModalResult::WorkspaceAdded { path, name } => self.add_workspace(path, name),
            ModalResult::WorktreeCreated {
                repo_id,
                name,
                branch,
                new_branch,
            } => self.create_worktree(repo_id, name, branch, new_branch, None, false),
            ModalResult::WorktreeFromIssue {
                repo_id,
                name,
                branch,
                pull_first,
                base_branch,
            } => self.create_worktree(repo_id, name, branch, true, base_branch, pull_first),
            ModalResult::SettingsSaved(settings) => {
                self.settings = *settings;
                // On every path that reaches Save the picker has already made
                // active == theme_name (commit applies, Esc reverts), so this
                // is not correction but ownership: the fold applies the state
                // it was handed, rather than trusting a dialog to have left
                // the global in the right place.
                crate::theme::set_active(&self.settings.theme_name);
                if let Err(error) = settings_service::save_settings(&self.settings) {
                    self.notify(format!("Could not save settings: {error}"), Severity::Error);
                } else {
                    self.notify("Settings saved", Severity::Information);
                }
                self.detail_index = 0;
                // The sidebar derives each row's branch suffix from
                // `branch_prefix`, so a changed prefix has to rebuild the rows
                // or they keep showing the old elision until something else does.
                self.rebuild_rows();
                // The spinner style or the tab look may have changed; the
                // sync re-sends exactly the tab values that differ.
                self.agents_sync();
            }
            // The picker already applied the theme live and `receive_child`
            // carried the slug into the Settings dialog; persisting waits for
            // Save.
            ModalResult::CustomButtonsSaved(_)
            | ModalResult::CustomButtonSaved(_)
            | ModalResult::ThemeChosen(_)
            | ModalResult::SpinnerChosen(_)
            | ModalResult::SpinnerSpeedChosen(_)
            | ModalResult::TabSeparatorChosen(_)
            | ModalResult::TabColourChosen(_) => {}
            ModalResult::Confirmed(action) => self.apply_confirmed(action),
            ModalResult::SessionRenamed {
                path,
                session_id,
                name,
                live_window_id,
            } => self.apply_session_rename(path, session_id, name, live_window_id),
        }
    }

    /// Run a committed session rename, live or stopped.
    fn apply_session_rename(
        &mut self,
        path: String,
        session_id: String,
        name: String,
        live_window_id: Option<String>,
    ) {
        match live_window_id {
            // Live: rename the tmux window and let the sync plugin adopt the
            // name into the session on its next hook — the same path a manual
            // tab rename takes, and the only safe one while Claude holds the
            // transcript open.
            Some(window_id) => {
                let tx = self.tx.clone();
                let shown = name.clone();
                tokio::spawn(async move {
                    let renamed = tokio::task::spawn_blocking(move || {
                        let renamed = tmux::rename_window_by_id(&window_id, &name);
                        // The badge on screen names the window; refresh it in
                        // the same breath so it does not spend the next sweep
                        // interval telling the user the name they just changed.
                        (renamed, crate::services::live::snapshot_checked())
                    })
                    .await
                    .ok();
                    match renamed {
                        Some((true, sessions)) => {
                            tx.info(format!(
                                "Window renamed to '{shown}' — the session follows on its next prompt"
                            ));
                            tx.send(AppEvent::LiveSessions { sessions });
                        }
                        _ => tx.error("Could not rename the window"),
                    }
                });
            }
            // Stopped: append the same record `/rename` writes, then re-read
            // the transcript so the card shows the new name in the same fold
            // that announces it.
            None => {
                let tx = self.tx.clone();
                // On a workspace pane the transcript is found the way the list
                // found it: in any folder below the workspace, or at the
                // repository worktree it ran in.
                let (scope, under) = self.scope_of(&path, &session_id);
                tokio::spawn(async move {
                    let (read_path, read_id, rename_name) =
                        (scope.clone(), session_id.clone(), name.clone());
                    let result = tokio::task::spawn_blocking(move || {
                        if under {
                            claude_session::rename_session_under(&read_path, &read_id, &rename_name)
                        } else {
                            claude_session::rename_session(&read_path, &read_id, &rename_name)
                        }
                    })
                    .await
                    .unwrap_or_else(|_| Err("the rename task panicked".to_string()));
                    let session = if result.is_ok() {
                        let (p, id) = (scope, session_id.clone());
                        tokio::task::spawn_blocking(move || {
                            if under {
                                claude_session::refresh_one_under(&p, &id)
                            } else {
                                claude_session::refresh_one(&p, &id)
                            }
                        })
                        .await
                        .ok()
                        .flatten()
                    } else {
                        None
                    };
                    tx.send(AppEvent::SessionRenamed {
                        path,
                        session_id,
                        session: Box::new(session),
                        result,
                    });
                });
            }
        }
    }

    fn apply_confirmed(&mut self, action: ConfirmAction) {
        match action {
            ConfirmAction::RemoveWorkspace(id) => self.remove_workspace(id),
            ConfirmAction::RemoveRepository(repo_id) => {
                self.state.remove_repository(repo_id);
                self.watch.git_common.remove(&repo_id);
                self.rebuild_rows();
                self.sync_sidebar_index();
                self.reload_detail();
                // Its admin folders leave the watch (a selection of nothing
                // skips the detail reload's own re-plan).
                self.watch_sync();
            }
            ConfirmAction::DeleteWorktree(worktree_id) => {
                self.spawn_worktree_removal(worktree_id, false);
            }
            ConfirmAction::ForceDeleteWorktree(worktree_id) => {
                self.spawn_worktree_removal(worktree_id, true);
            }
            ConfirmAction::DeleteClaudeSession {
                path,
                session_id,
                title,
            } => {
                let tx = self.tx.clone();
                let (task_path, under) = self.scope_of(&path, &session_id);
                let task_id = session_id.clone();
                tokio::spawn(async move {
                    let result = tokio::task::spawn_blocking(move || {
                        // The guard that disabled Del read a map up to a scan
                        // old; a session resumed since would lose its
                        // transcript out from under a running Claude. Ask
                        // the process table again at the moment of truth —
                        // and refuse when it cannot be asked.
                        match crate::services::live::session_place(&task_id) {
                            None => {
                                return Err("could not check whether it is running".to_string());
                            }
                            Some(Some(live)) => {
                                return Err(match live.place {
                                    crate::services::live::LivePlace::Window {
                                        window_name,
                                        ..
                                    } => format!("it is open in window '{window_name}'"),
                                    crate::services::live::LivePlace::Elsewhere { .. } => {
                                        "it is running elsewhere".to_string()
                                    }
                                });
                            }
                            Some(None) => {}
                        }
                        if under {
                            claude_session::delete_session_under(&task_path, &task_id)
                        } else {
                            claude_session::delete_session(&task_path, &task_id)
                        }
                    })
                    .await
                    .unwrap_or_else(|_| Err("the delete task panicked".to_string()));
                    tx.send(AppEvent::SessionDeleted {
                        path,
                        session_id,
                        title,
                        result,
                    });
                });
            }
            ConfirmAction::SwitchToWindow {
                window_id,
                window_name,
            } => {
                if tmux::select_window(&window_id) {
                    self.notify(format!("Switched to {window_name}"), Severity::Information);
                } else {
                    // The window closed between the scan and the click; the
                    // next sweep drops its badge.
                    self.notify(format!("Window {window_name} is gone"), Severity::Warning);
                    self.request_live_scan();
                }
            }
        }
    }

    /// Run a worktree removal in the background. The entry leaves state only
    /// when git has actually removed the worktree — the fold decides, so a
    /// dirty refusal can stop with everything intact.
    fn spawn_worktree_removal(&mut self, worktree_id: Uuid, force: bool) {
        let Some((repo, worktree)) = self.state.find_worktree(worktree_id) else {
            return;
        };
        // A second confirm on the same worktree while git is still running
        // would race a duplicate removal and stack a second destructive modal.
        if !self.removals_in_flight.insert(worktree_id) {
            return;
        }
        let repo_path = repo.source_path.clone();
        let worktree_path = worktree.path.clone();
        let name = worktree.name.clone();
        // Immediate feedback: on a large tree the round trip takes seconds and
        // the frame would otherwise be identical to the one before confirming.
        self.notify(format!("Deleting '{name}'…"), Severity::Information);
        let tx = self.tx.clone();
        tokio::spawn(async move {
            let outcome = if force {
                git::force_remove_worktree(&repo_path, &worktree_path)
                    .await
                    .map(|()| git::RemoveOutcome::Removed)
            } else {
                git::remove_worktree(&repo_path, &worktree_path).await
            }
            .map_err(|error| error.to_string());
            tx.send(AppEvent::WorktreeRemoveResult {
                worktree_id,
                outcome,
            });
        });
    }

    pub(super) fn on_branches(
        &mut self,
        repo_id: Uuid,
        branches: Vec<String>,
        remotes: Vec<String>,
        current_branch: String,
        target: BranchTarget,
    ) {
        match target {
            BranchTarget::RefetchOpenModal => {
                if let Some(Modal::CreateFromIssue(modal)) = self.modals.last_mut() {
                    modal.update_branches(branches, remotes, &current_branch);
                }
            }
            BranchTarget::AddWorktree => {
                let Some(repo) = self.state.find_repository(repo_id) else {
                    return;
                };
                // The modal previews `<forest_dir>/<repo>/<name>`; a
                // repository inside a workspace nests one level deeper
                // (issue #74 R8), so the preview says where it will land.
                let mut forest_dir = settings_service::get_forest_path();
                if let Some(workspace) = self.state.workspace_of(repo) {
                    forest_dir = forest_dir.join(&workspace.name);
                }
                self.modals
                    .push(Modal::AddWorktree(Box::new(AddWorktreeModal::new(
                        repo,
                        branches,
                        remotes,
                        forest_dir,
                        self.settings.branch_prefix.clone(),
                    ))));
            }
            BranchTarget::CreateFromIssue => {
                let Some(issue) = self.pending_issue.take() else {
                    return;
                };
                let Some(repo) = self.state.find_repository(repo_id) else {
                    return;
                };
                // Previewed where the create will put it (issue #74 R8).
                let mut forest_dir = settings_service::get_forest_path();
                if let Some(workspace) = self.state.workspace_of(repo) {
                    forest_dir = forest_dir.join(&workspace.name);
                }
                self.modals
                    .push(Modal::CreateFromIssue(Box::new(CreateFromIssueModal::new(
                        repo,
                        &issue,
                        branches,
                        remotes,
                        forest_dir,
                        &self.settings.branch_prefix,
                        &current_branch,
                    ))));
            }
        }
    }

    // ------------------------------------------------------------------ actions

    fn load_branches_then(&mut self, repo_id: Uuid, target: BranchTarget) {
        let Some(repo) = self.state.find_repository(repo_id) else {
            return;
        };
        let path = repo.source_path.clone();
        let tx = self.tx.clone();
        tokio::spawn(load_branches(tx, path, repo_id, target));
    }

    pub(super) fn action_add_worktree(&mut self) {
        match self.state.selection.repository_id() {
            Some(repo_id) => self.load_branches_then(repo_id, BranchTarget::AddWorktree),
            None => self.notify("Select a repository first", Severity::Warning),
        }
    }

    pub(super) fn action_toggle_archive(&mut self) {
        let Some(worktree_id) = self.state.selection.worktree_id() else {
            return;
        };
        let archived = self
            .state
            .find_worktree(worktree_id)
            .map(|(_, w)| w.is_archived)
            .unwrap_or(false);
        self.state.set_archived(worktree_id, !archived);
        self.rebuild_rows();
        self.sync_sidebar_index();
        self.reload_detail();
    }

    pub(super) fn action_delete(&mut self) {
        if let Some(workspace) = self.state.selected_workspace() {
            let name = workspace.name.clone();
            let id = workspace.id;
            self.modals.push(Modal::Confirm(ConfirmModal::new(
                "Remove Workspace",
                format!("Remove '{name}' from forestui? The folder is not touched."),
                ConfirmAction::RemoveWorkspace(id),
            )));
        } else if let Some((_repo, worktree)) = self.state.selected_worktree() {
            let name = worktree.name.clone();
            let id = worktree.id;
            if self.removals_in_flight.contains(&id) {
                return;
            }
            self.modals.push(Modal::Confirm(ConfirmModal::new(
                "Delete Worktree",
                format!("Permanently delete '{name}'?"),
                ConfirmAction::DeleteWorktree(id),
            )));
        } else if let Some(repo) = self.state.selected_repository() {
            // A repository inside a workspace is untracked only with its
            // workspace (issue #74 R5).
            if self.state.workspace_of(repo).is_some() {
                return;
            }
            let name = repo.name.clone();
            let id = repo.id;
            self.modals.push(Modal::Confirm(ConfirmModal::new(
                "Remove Repository",
                format!("Remove '{name}' from forestui?"),
                ConfirmAction::RemoveRepository(id),
            )));
        }
    }

    fn custom_button(&self, index: usize) -> Option<CustomClaudeButton> {
        self.settings.custom_buttons.get(index).cloned()
    }

    fn session_id(&self, index: usize) -> Option<String> {
        self.sessions
            .as_ref()
            .and_then(|s| s.get(index))
            .map(|s| s.id.clone())
    }

    /// The folder to resume session `index` in: where it was started. `None`
    /// (with a warning) when that folder is gone.
    fn resume_dir(&mut self, index: usize, pane_path: &str) -> Option<String> {
        let home = self
            .session_at(index)
            .map(|s| self.session_home(pane_path, s))
            .unwrap_or_else(|| pane_path.to_string());
        if home != pane_path && !crate::util::path_exists(&home) {
            self.notify(
                format!("Directory no longer exists: {home}"),
                Severity::Error,
            );
            return None;
        }
        Some(home)
    }

    fn session_at(&self, index: usize) -> Option<&crate::models::ClaudeSession> {
        self.sessions.as_ref().and_then(|s| s.get(index))
    }

    /// The duplicate-open guard. A resume aimed at a session that is already
    /// running would start a second Claude on the same transcript — two
    /// conversations diverging from one history, exactly the mess the
    /// liveness tracking exists to prevent. The card already offers "Go to
    /// tab" instead of a launch for a live session; this catches a card drawn
    /// a moment before the live map caught up. A session in one of our
    /// windows gets an offer to switch there; one live elsewhere is refused
    /// outright — never two Claudes on one conversation. Returns true when
    /// the guard took the action over.
    ///
    /// Only a *running* session guards — the live map holds nothing else. A
    /// window whose Claude exited leaves the session free to resume anywhere,
    /// deliberately: the shell prompt left behind holds nothing.
    pub(super) fn guard_open_session(
        &mut self,
        index: usize,
        path: &str,
        yolo: bool,
        custom_button: Option<usize>,
    ) -> bool {
        // A resume of this session was just checked or started: a second
        // click must not start another Claude — whether or not the live map
        // has caught up yet (it may already have dropped the crashed one).
        // Entries past the gap say nothing any more.
        self.resumes_in_flight
            .retain(|_, at| at.elapsed() < super::RESUME_GAP);
        if self.session_id(index).is_some_and(|id| {
            self.resumes_in_flight.contains_key(&id) || self.resume_checks.contains(&id)
        }) {
            self.notify(
                "This session is already being opened",
                Severity::Information,
            );
            return true;
        }
        let Some(session) = self.session_at(index) else {
            return false;
        };
        // Unit tests have no runtime for the check: they decide from the map.
        if cfg!(test) {
            let Some(place) = self.live_sessions.get(&session.id).map(|l| l.place.clone()) else {
                return false;
            };
            self.refuse_or_offer(place);
            return true;
        }
        // The map can be a moment older than the process table — a Claude
        // started on this session elsewhere since the last scan, or one that
        // just exited — so every resume asks the process table first-hand,
        // off the loop, and goes on in `fold_resume_checked`. A suspended
        // Claude (Ctrl-Z) is still a process: `fg` continues it, so it is
        // offered rather than resumed a second time.
        let check = crate::event::ResumeCheck {
            found: None,
            home: self.session_home(path, session),
            session_id: session.id.clone(),
            yolo,
            custom_button,
            seed: self.session_window_name(index),
        };
        self.resume_checks.insert(session.id.clone());
        let tx = self.tx.clone();
        tokio::spawn(async move {
            let id = check.session_id.clone();
            let found = tokio::task::spawn_blocking(move || {
                crate::services::live::session_place(&id).map(|found| found.map(|live| live.place))
            })
            .await
            .ok()
            .flatten();
            tx.send(AppEvent::ResumeChecked(Box::new(
                crate::event::ResumeCheck { found, ..check },
            )));
        });
        true
    }

    /// A session already running: an offer to switch to its window, or —
    /// somewhere forestui will not take the user — a refusal. Resuming there
    /// anyway would run two Claudes on one conversation.
    fn refuse_or_offer(&mut self, place: crate::services::live::LivePlace) {
        match place {
            crate::services::live::LivePlace::Window {
                window_id,
                window_name,
            } => self.offer_switch(window_id, window_name),
            crate::services::live::LivePlace::Elsewhere { pid } => self.notify(
                format!(
                    "This session is live elsewhere (pid {pid}) — a second Claude \
                     would fork the conversation"
                ),
                Severity::Warning,
            ),
        }
    }

    /// Offer to switch to the window a session is open in, instead of
    /// starting a second Claude on it.
    fn offer_switch(&mut self, window_id: String, window_name: String) {
        self.modals.push(Modal::Confirm(ConfirmModal::new(
            "Session Already Open",
            format!("This session is running in window '{window_name}'.\nSwitch to it?"),
            ConfirmAction::SwitchToWindow {
                window_id,
                window_name,
            },
        )));
    }

    /// Fold the resume guard's check: a session no process runs is resumed
    /// where it was started; one that runs is offered (its window) or
    /// refused (elsewhere), wherever the check found it — not where the map
    /// last put it. A check that could not run starts nothing.
    pub(super) fn fold_resume_checked(&mut self, check: crate::event::ResumeCheck) {
        self.resume_checks.remove(&check.session_id);
        // Nothing is started on these paths; the next click may check again.
        match check.found {
            None => {
                self.notify(
                    "Could not check whether this session is already running (the process \
                     list or tmux did not answer), so it was not started",
                    Severity::Error,
                );
                return;
            }
            Some(Some(place)) => {
                self.refuse_or_offer(place);
                return;
            }
            Some(None) => {}
        }
        // Another resume of this session started while this check ran: one
        // Claude per conversation.
        if self.resumes_in_flight.contains_key(&check.session_id) {
            self.notify(
                "This session is already being opened",
                Severity::Information,
            );
            return;
        }
        // Resuming: the id stays in flight for `RESUME_GAP`, so a second click
        // cannot start another Claude before the new one's heartbeat lands.
        // Its badge is stale: the live map catches up behind the resume.
        self.request_live_scan();
        if !crate::util::path_exists(&check.home) {
            // Nothing was started; the next click may try again at once.
            self.notify(
                format!("Directory no longer exists: {}", check.home),
                Severity::Error,
            );
            return;
        }
        let custom = check.custom_button.and_then(|i| self.custom_button(i));
        // The button was removed while the check ran: starting a plain
        // Claude instead would not be what was clicked.
        if check.custom_button.is_some() && custom.is_none() {
            self.notify("That button no longer exists", Severity::Warning);
            return;
        }
        // The live map may still show the session in the window of a Claude
        // that just exited, until the new one reports; that sighting must
        // not end the hold.
        if let Some(live) = self.live_sessions.get(&check.session_id) {
            self.resume_stale_windows
                .insert(check.session_id.clone(), live.place.key());
        }
        self.start_claude(
            &check.home,
            Some(&check.session_id),
            check.yolo,
            custom,
            check.seed,
        );
    }

    /// The name the user gave this session, if any. Resuming a named session
    /// names its window after the session, so the tab says which conversation
    /// it holds rather than repeating the worktree already selected on screen.
    fn session_window_name(&self, index: usize) -> Option<String> {
        self.sessions
            .as_ref()
            .and_then(|s| s.get(index))
            .and_then(|s| s.custom_title.clone())
    }

    pub fn run_action(&mut self, action: Action) {
        let Some(path) = self.state.selected_path() else {
            return;
        };

        // Opening a window in a directory that is gone silently lands the shell
        // in $HOME and lies about where it is, so refuse instead.
        let needs_directory = matches!(
            action,
            Action::Sync
                | Action::Editor
                | Action::Terminal
                | Action::Files
                | Action::ClaudeNew
                | Action::ClaudeYolo
                | Action::ClaudeCustom(_)
                | Action::ResumeSession(_)
                | Action::ResumeYolo(_)
                | Action::ResumeCustom { .. }
        );
        if needs_directory && !crate::util::path_exists(&path) {
            self.notify(
                format!("Directory no longer exists: {path}"),
                Severity::Error,
            );
            return;
        }

        // New windows open in the selected node's own folder (issue #74 R6).
        let opens_window = matches!(
            action,
            Action::Editor
                | Action::Terminal
                | Action::Files
                | Action::ClaudeNew
                | Action::ClaudeYolo
                | Action::ClaudeCustom(_)
        );
        let launch = if opens_window {
            match self.launch_dir() {
                Some(dir) => dir,
                None => {
                    self.notify("The workspace folder no longer exists", Severity::Warning);
                    return;
                }
            }
        } else {
            path.clone()
        };

        match action {
            Action::Sync => self.sync(path),
            Action::AddWorktree => self.action_add_worktree(),
            Action::Editor => self.open_in_editor(&launch),
            Action::Terminal => self.open_in_terminal(&launch),
            Action::Files => self.open_in_file_manager(&launch),
            Action::ClaudeNew => self.start_claude(&launch, None, false, None, None),
            Action::ClaudeYolo => self.start_claude(&launch, None, true, None, None),
            Action::ClaudeCustom(index) => {
                if let Some(button) = self.custom_button(index) {
                    self.start_claude(&launch, None, false, Some(button), None);
                }
            }
            Action::ResumeSession(index) => {
                if !self.guard_open_session(index, &path, false, None)
                    && let Some(id) = self.session_id(index)
                    && let Some(home) = self.resume_dir(index, &path)
                {
                    let seed = self.session_window_name(index);
                    self.start_claude(&home, Some(&id), false, None, seed);
                }
            }
            Action::ResumeYolo(index) => {
                if !self.guard_open_session(index, &path, true, None)
                    && let Some(id) = self.session_id(index)
                    && let Some(home) = self.resume_dir(index, &path)
                {
                    let seed = self.session_window_name(index);
                    self.start_claude(&home, Some(&id), true, None, seed);
                }
            }
            Action::ResumeCustom { button, session } => {
                if !self.guard_open_session(session, &path, false, Some(button))
                    && let (Some(id), Some(button)) =
                        (self.session_id(session), self.custom_button(button))
                    && let Some(home) = self.resume_dir(session, &path)
                {
                    let seed = self.session_window_name(session);
                    self.start_claude(&home, Some(&id), false, Some(button), seed);
                }
            }
            Action::GoToTab { window_id, .. } => {
                if !tmux::select_window(&window_id) {
                    // The window closed between the scan and the click; the
                    // next scan redraws the card.
                    let name = self
                        .live_sessions
                        .values()
                        .flat_map(|live| live.copies())
                        .find_map(|copy| match copy.place {
                            crate::services::live::LivePlace::Window {
                                window_id: id,
                                window_name,
                            } if id == window_id => Some(window_name),
                            _ => None,
                        })
                        .unwrap_or(window_id);
                    self.notify(format!("Window {name} is gone"), Severity::Warning);
                    self.request_live_scan();
                }
            }
            // Drawn disabled, so never reached through a click or Enter.
            Action::LiveElsewhere(_) => {}
            Action::RemoveWorkspace => self.action_delete(),
            Action::RenameSession(index) => self.action_rename_session(index, &path),
            Action::TogglePinSession(index) => self.action_toggle_pin(index, &path),
            Action::DeleteSession(index) => self.action_delete_session(index, &path),
            Action::RefreshIssues => {
                // The cache is keyed by the *repository* path — `path` here is
                // the selected path, which for a worktree row would be the
                // worktree's directory and would invalidate nothing.
                if let Some(repo) = self.state.selected_repository() {
                    let repo_path = repo.source_path.clone();
                    github::invalidate_cache(&repo_path);
                    // The spinner is deliberate: the user asked for a refresh
                    // and gets feedback.
                    self.issues = None;
                    self.fetch_issues();
                }
            }
            Action::CreateFromIssue(index) => {
                // The issue is captured here rather than looked up again when
                // the branches land: `issues` is replaced wholesale by every
                // refresh and by selecting another repository, so an index held
                // across the branch load could resolve to a different issue —
                // or to another repository's issue entirely, which then built a
                // worktree in the wrong repository.
                if let Some(repo_id) = self.state.selection.repository_id()
                    && let Some(issue) = self.issues.as_ref().and_then(|i| i.get(index)).cloned()
                {
                    self.pending_issue = Some(issue);
                    self.load_branches_then(repo_id, BranchTarget::CreateFromIssue);
                }
            }
            Action::RemoveRepository | Action::Delete => self.action_delete(),
            Action::Archive | Action::Unarchive => self.action_toggle_archive(),
        }
    }

    fn action_rename_session(&mut self, index: usize, path: &str) {
        let Some(session) = self.session_at(index) else {
            return;
        };
        let id = session.id.clone();
        // A session running somewhere unreachable can be renamed by neither
        // mechanism: no window to rename, and its Claude is mid-write on the
        // transcript an append would race.
        let live_window = match self.live_sessions.get(&id).map(|live| &live.place) {
            Some(crate::services::live::LivePlace::Elsewhere { .. }) => {
                self.notify(
                    "Session is running elsewhere — rename it there with /rename",
                    Severity::Warning,
                );
                return;
            }
            Some(crate::services::live::LivePlace::Window {
                window_id,
                window_name,
            }) => Some((window_id.clone(), window_name.clone())),
            None => None,
        };
        // The dialog opens on the name the card shows, cursor at the end —
        // the way tmux's own rename prompt continues the existing name. For a
        // live session the window's current name is the truest form (the two
        // are one string by design); a stopped one falls back through the
        // chosen title to whatever the card is displaying, so the field is
        // never empty on a session that visibly has a name.
        let current = live_window
            .as_ref()
            .map(|(_, name)| name.clone())
            .or_else(|| session.custom_title.clone())
            .unwrap_or_else(|| session.title.clone());
        self.modals
            .push(Modal::RenameSession(crate::modal::RenameSessionModal::new(
                path.to_string(),
                id,
                current,
                live_window,
            )));
    }

    fn action_toggle_pin(&mut self, index: usize, path: &str) {
        let Some(id) = self.session_id(index) else {
            return;
        };
        self.state.toggle_pin(path, &id);
        self.sort_visible_sessions();
        self.report_save_error();
    }

    fn action_delete_session(&mut self, index: usize, path: &str) {
        let Some(session) = self.session_at(index) else {
            return;
        };
        // The control is drawn disabled for a live session, but the drawn
        // snapshot can be a sweep older than the map — refuse here too.
        if let Some(live) = self.live_sessions.get(&session.id) {
            let place = match &live.place {
                crate::services::live::LivePlace::Window { window_name, .. } => {
                    format!("open in window '{window_name}'")
                }
                crate::services::live::LivePlace::Elsewhere { pid } => {
                    format!("running elsewhere (pid {pid})")
                }
            };
            self.notify(
                format!("Session is {place} — close it first"),
                Severity::Warning,
            );
            return;
        }
        let title = crate::util::truncate(&session.title, 40);
        let count = session.message_count;
        let msgs = if count == 1 { "message" } else { "messages" };
        self.modals.push(Modal::Confirm(ConfirmModal::new(
            "Delete Session",
            format!("Permanently delete '{title}' ({count} {msgs})?\nThere is no undo."),
            ConfirmAction::DeleteClaudeSession {
                path: path.to_string(),
                session_id: session.id.clone(),
                title: session.title.clone(),
            },
        )));
    }

    fn sync(&mut self, path: String) {
        self.notify("Syncing...", Severity::Information);
        let tx = self.tx.clone();
        tokio::spawn(async move {
            match git::pull(&path).await {
                Ok(()) => {
                    tx.info("Sync complete");
                    tx.send(AppEvent::ReloadDetail);
                }
                Err(error) => tx.error(format!("Sync failed: {error}")),
            }
        });
    }

    fn open_in_editor(&mut self, path: &str) {
        let editor = self.settings.default_editor.clone();

        if tmux::is_inside_tmux() && tmux::is_tui_editor(&editor) {
            let name = self.state.tmux_window_name(path);
            match tmux::create_editor_window(&name, path, &editor) {
                Some(tmux::EditorWindow::Opened(window_id, window_name)) => {
                    self.agents_track_window(&window_id, tmux::WindowKind::Edit.as_str());
                    self.notify(
                        format!("Opened {editor} in {window_name}"),
                        Severity::Information,
                    );
                    return;
                }
                Some(tmux::EditorWindow::Reused) => return,
                // Starting the editor again, outside tmux, would put a
                // second editor on the same files where nobody can see it.
                Some(tmux::EditorWindow::Unreachable) => {
                    self.notify("Could not switch to the editor window", Severity::Error);
                    return;
                }
                None => {}
            }
        }

        // GUI editor, or not inside tmux: spawn it detached.
        let mut parts = editor.split_whitespace();
        let Some(program) = parts.next() else {
            return;
        };
        let args: Vec<&str> = parts.collect();
        match std::process::Command::new(program)
            .args(&args)
            .arg(path)
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .spawn()
        {
            Ok(_) => self.notify(format!("Opened in {program}"), Severity::Information),
            Err(_) => self.notify(format!("Editor '{editor}' not found"), Severity::Error),
        }
    }

    fn open_in_terminal(&mut self, path: &str) {
        let name = self.state.tmux_window_name(path);
        if let Some((window_id, window_name)) = tmux::create_shell_window(&name, path) {
            self.agents_track_window(&window_id, tmux::WindowKind::Term.as_str());
            self.notify(
                format!("Opened terminal in {window_name}"),
                Severity::Information,
            );
        } else {
            self.notify("Failed to create terminal window", Severity::Error);
        }
    }

    fn open_in_file_manager(&mut self, path: &str) {
        let name = self.state.tmux_window_name(path);
        if let Some((window_id, window_name)) = tmux::create_mc_window(&name, path) {
            self.agents_track_window(&window_id, tmux::WindowKind::Files.as_str());
            self.notify(format!("Opened mc in {window_name}"), Severity::Information);
        } else {
            self.notify("Failed to create mc window", Severity::Error);
        }
    }

    fn start_claude(
        &mut self,
        path: &str,
        resume_session_id: Option<&str>,
        yolo: bool,
        custom: Option<CustomClaudeButton>,
        seed_name: Option<String>,
    ) {
        // Every resume, however it got here (a plain one of a session the
        // live map had already dropped, too), holds off a second one of the
        // same session until the new Claude has had time to report.
        if let Some(id) = resume_session_id {
            self.resumes_in_flight
                .insert(id.to_string(), std::time::Instant::now());
        }
        let opening_name =
            tmux::opening_window_name(seed_name.as_deref(), &self.state.tmux_window_name(path));
        let launch = tmux::ClaudeLaunch {
            resume_session_id,
            yolo,
            custom_command: custom.as_ref().map(|b| b.command.as_str()),
            custom_prefix: custom.as_ref().map(|b| b.prefix.as_str()),
            remote_control: self.settings.remote_control
                && crate::services::claude_cli::remote_control_supported(),
        };
        let window = tmux::create_claude_window(&opening_name, path, launch);

        match window {
            Some((window_id, window_name)) => {
                // Dress the window now, before the live scan can see Claude
                // running in it: its tag and tab format are in place from
                // the first frame.
                self.agents_track_window(&window_id, launch.tag());
                let verb = if resume_session_id.is_some() {
                    "Resuming"
                } else {
                    "Started"
                };
                let label = match (&custom, yolo) {
                    (Some(button), _) => format!(" ({})", button.label),
                    (None, true) => " (YOLO)".to_string(),
                    (None, false) => String::new(),
                };
                self.notify(
                    format!("{verb} Claude{label} in {window_name}"),
                    Severity::Information,
                );
            }
            None => {
                // Nothing started: a retry must not be told "already resuming".
                if let Some(id) = resume_session_id {
                    self.resumes_in_flight.remove(id);
                }
                self.notify("Failed to create Claude window", Severity::Error);
            }
        }
    }

    pub(super) fn submit_rename(&mut self, field: Field) {
        let Some((repo, worktree)) = self.state.selected_worktree() else {
            return;
        };
        let repo_path = repo.source_path.clone();
        let worktree_id = worktree.id;
        let old_name = worktree.name.clone();
        let old_branch = worktree.branch.clone();
        let old_path = PathBuf::from(&worktree.path);

        match field {
            Field::WorktreeName => {
                let new_name = self.name_input.value().to_string();
                if new_name.is_empty() || new_name == old_name {
                    return;
                }
                let new_path = old_path
                    .parent()
                    .map(|p| p.join(&new_name))
                    .unwrap_or_else(|| PathBuf::from(&new_name));

                // Everything that touches the filesystem — the existence
                // probe, the directory rename, the session-history migration,
                // the git repair — runs off the loop; a slow disk must not
                // freeze the UI mid-keystroke. The result comes back as an
                // event and only the main loop touches state.
                //
                // While it runs, a worktree scan must not act on what a
                // listing says about this entry: after `git worktree repair`
                // the listing shows the new path while the config still holds
                // the old one, which reads as "removed" to the reconcile.
                // Every exit below releases the protection by event.
                self.renames_in_flight.insert(worktree_id);
                let tx = self.tx.clone();
                tokio::spawn(async move {
                    if tokio::fs::try_exists(&new_path).await.unwrap_or(false) {
                        tx.error("Path already exists");
                        tx.send(AppEvent::WorktreeRenameAborted { worktree_id });
                        return;
                    }
                    if let Err(error) = tokio::fs::rename(&old_path, &new_path).await {
                        tx.error(format!("Rename failed: {error}"));
                        tx.send(AppEvent::WorktreeRenameAborted { worktree_id });
                        return;
                    }
                    let (migrate_old, migrate_new) = (old_path.clone(), new_path.clone());
                    let _ = tokio::task::spawn_blocking(move || {
                        claude_session::migrate_sessions(&migrate_old, &migrate_new);
                    })
                    .await;
                    // The directory has moved either way; a failed repair is
                    // reported but must not strand state on the old path.
                    if let Err(error) = git::repair_worktree(&repo_path, &new_path).await {
                        tx.error(format!("Rename failed: {error}"));
                    }
                    tx.send(AppEvent::WorktreeRenamed {
                        worktree_id,
                        name: new_name,
                        path: new_path.to_string_lossy().to_string(),
                    });
                });
            }
            Field::BranchName => {
                let new_branch = self.branch_input.value().to_string();
                if new_branch.is_empty() || new_branch == old_branch {
                    return;
                }
                let worktree_path = worktree.path.clone();
                // Reconcile-protected like the directory rename: a listing
                // captured mid-rename must not "correct" the branch either
                // direction while git is still deciding.
                self.renames_in_flight.insert(worktree_id);
                let tx = self.tx.clone();
                let requested = new_branch.clone();
                tokio::spawn(async move {
                    match git::rename_branch(&worktree_path, &old_branch, &requested).await {
                        // Folded on success only. Writing the name up front left
                        // the config — and the sidebar — permanently showing a
                        // branch git had refused to create.
                        Ok(()) => tx.send(AppEvent::WorktreeBranchRenamed {
                            worktree_id,
                            branch: requested,
                        }),
                        Err(error) => {
                            tx.error(format!("Branch rename failed: {error}"));
                            tx.send(AppEvent::WorktreeRenameAborted { worktree_id });
                        }
                    }
                });
            }
        }
    }

    fn add_repository(&mut self, path: String) {
        let name = Path::new(&path)
            .file_name()
            .map(|n| n.to_string_lossy().to_string())
            .unwrap_or_else(|| path.clone());
        let repo = Repository::new(name, path);
        let repo_id = repo.id;
        self.state.add_repository(repo);
        self.state.select_repository(repo_id);
        self.rebuild_rows();
        self.sync_sidebar_index();
        self.reload_detail();
        // Existing worktrees appear via the same reconcile scan that keeps
        // them fresh afterwards — there is no one-shot import to opt into.
        self.scan_worktrees(repo_id);
        // Its git admin folder joins the watch once git names it.
        self.resolve_git_common_dirs();
    }

    fn create_worktree(
        &mut self,
        repo_id: Uuid,
        name: String,
        branch: String,
        new_branch: bool,
        base_branch: Option<String>,
        pull_first: bool,
    ) {
        let Some(repo) = self.state.find_repository(repo_id) else {
            return;
        };
        let source_path = repo.source_path.clone();
        // `<forest>/<repo>/<name>`, or `<forest>/<workspace>/<repo>/<name>`
        // for a repository inside a workspace (issue #74 R8). git refuses a
        // folder that already exists, so a collision fails with its error.
        let worktree_path = settings_service::get_forest_path()
            .join(self.state.worktree_parent(repo))
            .join(&name);
        let tx = self.tx.clone();
        // Hold the repository's scans until this create has folded: git
        // writes `.git/worktrees/<name>` before the checkout finishes, and the
        // watch on it would otherwise let a scan adopt the half-made tree
        // under a name of its own, a moment before this flow's entry lands.
        *self.creates_in_flight.entry(repo_id).or_insert(0) += 1;

        tokio::spawn(async move {
            // Released on every way out of this task — success, failure, or
            // a panic unwinding it — so a create can never hold the
            // repository's scans for the rest of the run.
            let _release = CreateEnded {
                tx: tx.clone(),
                repo_id,
            };
            if pull_first {
                tx.info("Pulling repo...");
                let _ = git::pull(&source_path).await;
            }

            // Record where the worktree stemmed from, for the detail header.
            let (base, base_ref) = if let Some(base) = base_branch.clone() {
                let reference = git::get_ref(&source_path, &base).await;
                (Some(base), reference)
            } else if new_branch {
                let current = git::get_current_branch(&source_path).await.ok();
                (current, git::get_ref(&source_path, "HEAD").await)
            } else {
                (
                    Some(branch.clone()),
                    git::get_ref(&source_path, &branch).await,
                )
            };

            // A worktree folder must never land inside another checkout:
            // a top-level repository named like a workspace can own a
            // worktree at `<forest>/acme/api`, exactly where workspace
            // `acme`'s repository `api` keeps its worktrees (issue #74 R8).
            // git refuses a folder that exists; a folder *inside* one it
            // would happily create, so that is refused here.
            let forest = settings_service::get_forest_path();
            if let Some(checkout) = checkout_holding(&worktree_path, &forest, &source_path) {
                tx.error(format!(
                    "Failed to create worktree: {} is inside the checkout at {}",
                    worktree_path.display(),
                    checkout.display()
                ));
                return;
            }
            if let Err(error) = git::create_worktree(
                &source_path,
                &worktree_path,
                &branch,
                new_branch,
                base_branch.as_deref(),
            )
            .await
            {
                tx.error(format!("Failed to create worktree: {error}"));
                return;
            }

            let mut worktree = Worktree::new(
                name.clone(),
                branch,
                worktree_path.to_string_lossy().to_string(),
            );
            worktree.base_branch = base;
            worktree.created_from_ref = base_ref;

            tx.send(AppEvent::WorktreeAdded {
                repo_id,
                worktree: Box::new(worktree),
            });
        });
    }
}

/// Sends [`AppEvent::WorktreeCreateEnded`] when dropped: the create task's
/// release of its hold on the repository's scans, on every exit. Dropped at
/// the end of the task, so after `WorktreeAdded` was sent on the same channel.
/// The *other* checkout a new worktree folder would land inside, if any: a
/// folder between the forest and the worktree path holding a `.git` (issue
/// #74 R8's collision — a top-level repository's worktree where a workspace
/// repository keeps its own). The repository's own main checkout does not
/// count: a repository cloned inside the forest folder puts its worktrees
/// beside it, as it always has. Blocking: run off the loop.
pub(super) fn checkout_holding(
    worktree_path: &std::path::Path,
    forest: &std::path::Path,
    own_checkout: &str,
) -> Option<std::path::PathBuf> {
    let own = std::fs::canonicalize(crate::util::expanduser(own_checkout)).ok();
    worktree_path
        .ancestors()
        .skip(1)
        .take_while(|dir| dir.starts_with(forest) && *dir != forest)
        .filter(|dir| dir.join(".git").exists())
        .find(|dir| own.is_none() || std::fs::canonicalize(dir).ok() != own)
        .map(|dir| dir.to_path_buf())
}

pub(super) struct CreateEnded {
    pub(super) tx: crate::event::EventTx,
    pub(super) repo_id: Uuid,
}

impl Drop for CreateEnded {
    fn drop(&mut self) {
        self.tx.send(AppEvent::WorktreeCreateEnded {
            repo_id: self.repo_id,
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::app::test_support::{
        a_live_elsewhere, a_live_window, a_session, app_with_fixture, key,
    };
    use ratatui::crossterm::event::KeyCode;

    #[tokio::test]
    async fn delete_asks_for_confirmation_first() {
        let (_dir, mut app) = app_with_fixture();
        app.handle_key(key(KeyCode::Down));
        let worktree_id = app
            .state
            .selection
            .worktree_id()
            .expect("worktree selected");

        app.handle_key(key(KeyCode::Char('d')));
        assert!(matches!(app.modals.last(), Some(Modal::Confirm(_))));
        // Still there: nothing is destroyed before the user says yes.
        assert!(app.state.find_worktree(worktree_id).is_some());

        app.handle_key(key(KeyCode::Char('y')));
        assert!(app.modals.is_empty());
        // Still there: the entry leaves state only when git reports success.
        assert!(app.state.find_worktree(worktree_id).is_some());

        app.handle_event(AppEvent::WorktreeRemoveResult {
            worktree_id,
            outcome: Ok(git::RemoveOutcome::Removed),
        });
        assert!(app.state.find_worktree(worktree_id).is_none());
    }

    #[tokio::test]
    async fn archive_toggle_moves_the_worktree_out_of_the_active_list() {
        let (_dir, mut app) = app_with_fixture();
        app.handle_key(key(KeyCode::Down));
        let worktree_id = app
            .state
            .selection
            .worktree_id()
            .expect("worktree selected");

        app.handle_key(key(KeyCode::Char('h')));
        let (_repo, worktree) = app.state.find_worktree(worktree_id).expect("still tracked");
        assert!(worktree.is_archived);
        assert_eq!(
            app.rows.len(),
            2,
            "one repo + one remaining active worktree"
        );
    }

    /// Resuming a session that is *running* must guard: an offer to switch
    /// when it sits in one of our windows, a refusal when it runs somewhere
    /// forestui will not take the user. A session with no live entry resumes
    /// freely here (outside tests it is checked first-hand on the way).
    ///
    /// Exercised through `guard_open_session` directly, never through
    /// `run_action(Resume…)`: the resume path really launches windows, and a
    /// test binary inherits the developer's own `TMUX_PANE` — an earlier
    /// version of this test opened a real window in a real tmux session.
    /// The `cfg!(test)` gate in `services::tmux` now makes that impossible,
    /// and this test stays off the launch path anyway.
    #[tokio::test]
    async fn resuming_an_open_session_offers_its_window_instead() {
        let (_dir, mut app) = app_with_fixture();
        let path = app.state.selected_path().expect("a selection");
        app.sessions = Some(vec![a_session("one")]);
        app.handle_event(AppEvent::LiveSessions {
            sessions: Some(vec![a_live_window("one")]),
        });

        assert!(app.guard_open_session(0, &path, false, None));

        let Some(crate::modal::Modal::Confirm(confirm)) = app.modals.last() else {
            panic!("the guard did not open a dialog: {:?}", app.modals.last());
        };
        assert!(matches!(
            confirm.action,
            crate::modal::ConfirmAction::SwitchToWindow { .. }
        ));
        assert!(confirm.message.contains("claude:demo:wt"));

        // Live elsewhere: nothing to offer and nothing to confirm — the
        // guard refuses, and no second Claude starts on the conversation.
        app.modals.clear();
        app.handle_event(AppEvent::LiveSessions {
            sessions: Some(vec![a_live_elsewhere("one", 4242)]),
        });
        assert!(app.guard_open_session(0, &path, true, None));
        assert!(app.modals.is_empty(), "no dialog: {:?}", app.modals.last());
        assert!(
            app.notifications
                .iter()
                .any(|n| n.text.contains("live elsewhere") && n.text.contains("4242")),
            "the refusal is said"
        );

        // No live entry at all: the guard declines and the resume may run.
        app.modals.clear();
        app.handle_event(AppEvent::LiveSessions {
            sessions: Some(Vec::new()),
        });
        assert!(!app.guard_open_session(0, &path, false, None));
        assert!(app.modals.is_empty(), "a free session must not guard");
    }

    /// Deleting a session asks first and really deletes after — and refuses
    /// outright while a window holds the transcript open.
    #[tokio::test]
    async fn deleting_a_session_confirms_then_folds_the_result() {
        let (_dir, mut app) = app_with_fixture();
        let path = app.state.selected_path().expect("a selection");
        app.meta.path = path.clone();
        app.sessions = Some(vec![a_session("one")]);
        app.state.toggle_pin(&path, "one");

        // Open in a window: refused with a warning, no dialog.
        app.live_sessions.insert("one".into(), a_live_window("one"));
        app.run_action(Action::DeleteSession(0));
        assert!(app.modals.is_empty(), "a live session must not confirm");
        assert!(
            app.notifications
                .iter()
                .any(|n| n.text.contains("close it first"))
        );

        // Not open: the confirm carries the session, and the fold removes the
        // card, drops the pin and announces.
        app.live_sessions.clear();
        app.run_action(Action::DeleteSession(0));
        let Some(crate::modal::Modal::Confirm(confirm)) = app.modals.last() else {
            panic!("no confirmation dialog");
        };
        assert!(matches!(
            confirm.action,
            crate::modal::ConfirmAction::DeleteClaudeSession { .. }
        ));

        app.handle_event(AppEvent::SessionDeleted {
            path: path.clone(),
            session_id: "one".into(),
            title: "session one".into(),
            result: Ok(()),
        });
        assert!(app.sessions.as_ref().is_some_and(Vec::is_empty));
        assert!(!app.state.is_pinned(&path, "one"), "the pin outlived it");
        assert!(
            app.notifications
                .iter()
                .any(|n| n.text.contains("Deleted session"))
        );

        // A failed delete keeps the card and says why.
        app.sessions = Some(vec![a_session("two")]);
        app.handle_event(AppEvent::SessionDeleted {
            path,
            session_id: "two".into(),
            title: "session two".into(),
            result: Err("permission denied".into()),
        });
        assert_eq!(app.sessions.as_ref().map(Vec::len), Some(1));
        assert!(
            app.notifications
                .iter()
                .any(|n| n.text.contains("permission denied"))
        );
    }

    /// The rename dialog continues the name that already exists, the way
    /// tmux's own rename prompt does: the window's name for a live session,
    /// the card's shown title otherwise — never an empty field on a session
    /// that visibly has a name.
    #[tokio::test]
    async fn the_rename_dialog_seeds_with_the_current_name() {
        let (_dir, mut app) = app_with_fixture();
        let path = app.state.selected_path().expect("a selection");
        app.meta.path = path.clone();

        // Unnamed session: the shown title is its first prompt.
        app.sessions = Some(vec![a_session("one")]);
        app.run_action(Action::RenameSession(0));
        let Some(crate::modal::Modal::RenameSession(modal)) = app.modals.last() else {
            panic!("no rename dialog");
        };
        assert_eq!(modal.name.value(), "session one");
        app.modals.clear();

        // A chosen name outranks the fallback title.
        app.sessions.as_mut().unwrap()[0].custom_title = Some("chosen name".into());
        app.run_action(Action::RenameSession(0));
        let Some(crate::modal::Modal::RenameSession(modal)) = app.modals.last() else {
            panic!("no rename dialog");
        };
        assert_eq!(modal.name.value(), "chosen name");
        app.modals.clear();

        // Live: the window's name is the truest form of the current name.
        app.live_sessions.insert("one".into(), a_live_window("one"));
        app.run_action(Action::RenameSession(0));
        let Some(crate::modal::Modal::RenameSession(modal)) = app.modals.last() else {
            panic!("no rename dialog");
        };
        assert_eq!(modal.name.value(), "claude:demo:wt");
        app.modals.clear();

        // An over-long fallback title is clipped to what typing could produce.
        app.live_sessions.clear();
        app.sessions.as_mut().unwrap()[0].custom_title = None;
        app.sessions.as_mut().unwrap()[0].title = "x".repeat(100);
        app.run_action(Action::RenameSession(0));
        let Some(crate::modal::Modal::RenameSession(modal)) = app.modals.last() else {
            panic!("no rename dialog");
        };
        assert_eq!(
            modal.name.value().chars().count(),
            crate::modal::MAX_SESSION_NAME_LENGTH
        );
    }

    #[tokio::test]
    async fn actions_refuse_to_run_against_a_missing_directory() {
        let (_dir, mut app) = app_with_fixture();
        app.handle_key(key(KeyCode::Down));

        // The fixture never creates the worktree directories on disk.
        app.run_action(Action::Terminal);
        assert_eq!(app.notifications.len(), 1);
        assert!(app.notifications[0].text.contains("no longer exists"));
        assert_eq!(app.notifications[0].severity, Severity::Error);
    }
}
