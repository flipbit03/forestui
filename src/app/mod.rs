//! Application state and the event loop's core: startup, the sidebar, the
//! background loads a selection kicks off, and event folding.
//!
//! The input handling lives beside it in focused modules: [`keys`] for the
//! keyboard, [`mouse`] for hit testing and scrolling, [`actions`] for what a
//! control does when activated, and [`detail`] for what the detail pane
//! contains.

mod actions;
pub mod agents;
pub mod detail;
mod keys;
mod mouse;
mod pane;
mod sessions;
mod sidebar;
mod startup;
pub(crate) mod watch;
mod workspaces;
mod worktrees;

pub use detail::{Action, DetailItem, Field};
pub use keys::bindings_for;
pub use mouse::{Direction, Hit, HitTarget, ModalClick, ScrollbarGeom};
pub use sidebar::SidebarRow;

use crate::event::{AppEvent, DetailMeta, EventTx, Severity};
use crate::modal::Modal;
use crate::models::{ClaudeSession, GitHubIssue, Settings};
use crate::services::{github, settings as settings_service};
use crate::state::AppState;
use crate::ui::widgets::TextInput;
use std::time::{Duration, Instant};
use uuid::Uuid;

/// How long a notification stays on screen.
pub const NOTIFICATION_TTL: Duration = Duration::from_secs(5);
pub const ISSUE_REFRESH_INTERVAL: Duration = Duration::from_secs(300);
/// The longest a session's Resume shuts out a second one; see
/// [`App::resumes_in_flight`]. The hold normally ends sooner, the moment the
/// live map shows the resumed session.
pub const RESUME_GAP: Duration = Duration::from_secs(30);
/// How often the live map is re-checked under tmux older than 3.2, which
/// pushes no window notices (everywhere else nothing re-checks it on a timer).
pub const LEGACY_LIVE_SCAN: Duration = Duration::from_secs(10);
pub const SESSION_LIMIT: usize = 5;
pub const ISSUE_LIMIT: usize = 10;
/// Lines the detail pane moves per wheel notch.
pub(super) const SCROLL_STEP: isize = 3;
/// Rows `PageUp` / `PageDown` move.
pub(super) const PAGE_STEP: isize = 10;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Focus {
    Sidebar,
    Detail,
}

#[derive(Debug, Clone)]
pub struct Notification {
    pub text: String,
    pub severity: Severity,
    pub created: Instant,
}

pub struct App {
    pub state: AppState,
    pub settings: Settings,
    pub tx: EventTx,
    pub version: String,

    pub focus: Focus,
    pub rows: Vec<SidebarRow>,
    pub sidebar_index: usize,
    pub detail_index: usize,

    /// `None` while the background load is still running.
    pub sessions: Option<Vec<ClaudeSession>>,
    pub issues: Option<Vec<GitHubIssue>>,
    pub meta: DetailMeta,

    pub gh_status: String,
    /// A newer forestui this run has learned about — installed and waiting
    /// for a restart, or available to `cargo install`. Set once by the startup
    /// check and never cleared: the running process stays the old build until
    /// it exits, so the title bar says so for as long as that is true. (A
    /// cargo install's notice comes back on the next launch too, until the
    /// user runs `cargo install` — that is still true as well.)
    pub pending_update: Option<crate::version_check::UpdateStatus>,
    pub modals: Vec<Modal>,
    pub notifications: Vec<Notification>,
    pub spinner_index: usize,
    pub last_issue_refresh: Instant,
    pub should_quit: bool,
    /// Paths with an issue fetch / session scan already running. Selection
    /// changes arrive far faster than the subprocess chains behind these
    /// panels; without the guard, bouncing across the sidebar stacks
    /// concurrent duplicate fetches for identical results.
    issues_in_flight: std::collections::HashSet<String>,
    sessions_in_flight: std::collections::HashSet<String>,
    /// Each workspace's child repositories from its last scan (issue #74
    /// D12); absent while the first scan runs.
    pub workspace_children: std::collections::HashMap<Uuid, Vec<String>>,
    /// Workspaces with a folder scan already running.
    workspace_scans_in_flight: std::collections::HashSet<Uuid>,
    /// Scans asked for while one for the same target was already running.
    /// Nothing re-checks on a timer any more, so a change that lands mid-scan
    /// must queue one more scan rather than be dropped by the in-flight guard
    /// — the last event of a burst would otherwise be lost for good.
    sessions_rescan: std::collections::HashSet<String>,
    /// forestui's own worktree creates still running, per repository. Their
    /// scans wait (queued in `worktree_rescan`) until the create has folded.
    pub(super) creates_in_flight: std::collections::HashMap<Uuid, usize>,
    /// Sessions whose Resume was checked or started and whose new Claude the
    /// live map does not show yet. A second Resume of one of them is ignored:
    /// until the new Claude reports, nothing else would stop another Claude
    /// starting on the same conversation. The hold ends when a live scan
    /// shows the session (the normal guard takes over: Switch to it), or at
    /// `RESUME_GAP` at the latest — a Claude that never came up frees it.
    pub(super) resumes_in_flight: std::collections::HashMap<String, Instant>,
    /// Where a held session was last seen before its resume (`LivePlace::
    /// key`): a scan already in flight may still show it there, and that
    /// sighting must not release the hold.
    pub(super) resume_stale_windows: std::collections::HashMap<String, String>,
    /// Sessions whose "is its Claude gone?" check is running. A second
    /// Resume meanwhile is ignored — independently of the hold above, which
    /// a live scan may release while the check runs.
    pub(super) resume_checks: std::collections::HashSet<String>,
    /// When the legacy-tmux liveness check last ran; see `LEGACY_LIVE_SCAN`.
    last_legacy_live_scan: Option<Instant>,
    worktree_rescan: std::collections::HashSet<Uuid>,
    workspace_rescan: std::collections::HashSet<Uuid>,
    /// For the selected workspace: its resolved root, and the listed
    /// sessions whose folder no longer exists — worked out when the list
    /// changes, never while drawing, which must not touch the disk.
    pub workspace_root: Option<std::path::PathBuf>,
    /// The selected workspace's repository worktrees, resolved the way
    /// Claude records a `cwd`, with the label their cards carry (`api:feat`).
    /// Worked out on selection so drawing never touches the disk.
    pub workspace_worktree_labels: Vec<(std::path::PathBuf, String)>,
    pub missing_homes: std::collections::HashSet<String>,
    /// The filesystem watcher and what it watches (`app/watch.rs`).
    pub(crate) watch: watch::WatchState,
    /// Repositories with a `git worktree list` scan already running — the same
    /// duplicate-work guard as above, keyed by repository.
    worktree_scans_in_flight: std::collections::HashSet<Uuid>,
    /// Session ids being re-read right now. Each one draws a spinner on its own
    /// card, so a slow transcript is visibly working rather than silently old.
    pub sessions_refreshing: std::collections::HashSet<String>,
    /// Where each Claude session is running, from the last live scan — a
    /// stamped tmux window or, via the plugin's heartbeat, anywhere else on
    /// the machine. A card whose id is here has a running Claude somewhere.
    pub live_sessions: std::collections::HashMap<String, crate::services::live::LiveSession>,
    /// One live scan at a time — it shells out to tmux once per sweep.
    live_scan_in_flight: bool,
    /// One exit watch per live claude process (`services/pid_watch.rs`):
    /// its exit — a crash and `kill -9` included — is a live scan at once.
    /// Each carries the watch's own number, so a late exit of a watch that
    /// was replaced (a reused pid) cannot drop its successor.
    exit_watches: std::collections::HashMap<u32, (u64, tokio::task::AbortHandle)>,
    exit_watch_seq: u64,
    /// Exits cannot be watched here: the agent engine re-checks liveness on
    /// a clock instead (`LIVENESS_CHECK`).
    pub(super) exits_unwatched: bool,
    /// What to call forestui's own tmux window, applied once the tmux
    /// connection is up.
    pub own_window_name: Option<String>,
    /// The agent status engine: what every Claude session is doing, and what
    /// tmux and the panes show for it (see `app/agents.rs`).
    pub agents: agents::Agents,
    /// Per-repository worktree mutation counter; see
    /// [`AppEvent::WorktreesScanned`]. Missing means 0 — repositories only
    /// enter the map once something about their worktrees changes.
    worktree_epochs: std::collections::HashMap<Uuid, u64>,
    /// Worktrees with a directory or branch rename running. Like
    /// [`App::removals_in_flight`], the reconcile must not act on what a
    /// listing says about these — it may describe the half-done rename.
    renames_in_flight: std::collections::HashSet<Uuid>,
    /// Worktrees with a removal running in the background. Guards duplicate
    /// removals, disables the Delete control, and holds quit until the results
    /// are folded (an orphaned git child would remove the tree on disk after
    /// the config was last saved).
    pub removals_in_flight: std::collections::HashSet<Uuid>,
    /// Quit was requested while removals were in flight; honoured when the
    /// last one folds. A second request quits immediately.
    pub quit_pending: bool,

    /// Clickable regions recorded by the renderers for the current frame.
    pub hits: Vec<Hit>,
    /// What the pointer is currently over, so controls can light up under it.
    pub hovered: Option<HitTarget>,
    /// Where the pointer last reported, so the hover can be re-resolved when
    /// the layout moves under a still pointer.
    pub pointer: Option<(u16, u16)>,
    /// Set by anything that changes what the next frame looks like. Pointer
    /// motion that does not change `hovered` leaves it alone, which is what
    /// keeps a moving mouse from repainting the app on every report.
    pub redraw: bool,

    /// Where the two panes were drawn, so the wheel can be routed to whichever
    /// one the pointer is over rather than to whichever one has focus.
    pub sidebar_rect: ratatui::layout::Rect,
    pub detail_rect: ratatui::layout::Rect,
    /// Both panes together, for the divider's arithmetic.
    pub body_rect: ratatui::layout::Rect,
    /// The sidebar width chosen by dragging the divider (issue #74 R12),
    /// live while a drag is under way; `settings.sidebar_width` is what was
    /// last saved.
    pub sidebar_width: u16,
    /// A drag of the divider is under way.
    pub divider_drag: bool,
    /// The drag under way has moved the divider from where it was drawn:
    /// only then does its release save — a plain click on it must not save
    /// a width clamped by a narrow terminal.
    pub divider_moved: bool,
    /// At the press: the width drawn and the width chosen. A release with no
    /// move puts the chosen one back, so widening the terminal later still
    /// brings it back.
    pub divider_grab: Option<(u16, u16)>,
    /// When the divider was last pressed, to tell a double-click.
    pub divider_last_press: Option<Instant>,

    /// First visible line of the detail pane.
    pub detail_scroll: u16,
    /// Set when the cursor moves by keyboard, so the next frame scrolls the
    /// focused control back into view. The wheel and the scrollbar deliberately
    /// do not set it.
    pub detail_follow_focus: bool,
    /// The scrollbar as the last frame drew it, or `None` when the content fits.
    pub scrollbar: Option<ScrollbarGeom>,
    /// Rows between the top of the thumb and where the pointer grabbed it, held
    /// for the duration of a drag so the thumb does not jump under the cursor.
    pub scroll_drag: Option<u16>,
    /// Repositories folded shut in the sidebar.
    pub collapsed: std::collections::HashSet<Uuid>,
    /// Whether to check for a newer release at startup; `--no-self-update`
    /// clears it.
    pub self_update: bool,
    /// Which optional terminal input modes this run asked for; `--no-hover`
    /// and `--no-focus-events` narrow it.
    pub input_modes: crate::terminal::InputModes,
    /// Whether *this* run turned tmux's server-wide `focus-events` on, and so
    /// has to turn it off again on the way out.
    focus_events_owned: bool,

    /// The detail items as the last frame drew them, each with whether it was
    /// enabled. Activation — a click or Enter — resolves against this snapshot
    /// rather than re-deriving the list, because a background event drained in
    /// the same batch (issues finishing, sessions landing) can grow or shrink
    /// the live list before the click is handled, silently remapping the index
    /// the user aimed at onto a different control. The snapshot is what was on
    /// screen, which is what the user acted on.
    pub drawn_items: Vec<(DetailItem, bool)>,

    pub name_input: TextInput,
    pub branch_input: TextInput,
    /// Worktree the rename inputs belong to, so a selection change resets them.
    pub(crate) rename_target: Option<Uuid>,
    /// Issue whose modal is waiting on a branch list to finish loading.
    /// The issue a Create-WT click captured, held across the branch load.
    pub(crate) pending_issue: Option<crate::models::GitHubIssue>,
}

impl App {
    pub fn new(tx: EventTx, version: String) -> Self {
        let state = AppState::load();
        let settings = settings_service::load_settings();
        let mut app = Self::with_state(tx, state, settings);
        app.version = version;
        app
    }

    /// Build an app around explicit state instead of reading disk.
    pub fn with_state(tx: EventTx, state: AppState, settings: Settings) -> Self {
        let sidebar_width = settings.sidebar_width;
        // The renderers read the active theme from the global; activate the
        // saved one before the first frame so launch never flashes the default.
        // `theme_name` carries the chosen slug — not `theme`, the inert
        // System/Dark/Light key older files still carry, which once silently
        // reset every launch to the default palette.
        crate::theme::set_active(&settings.theme_name);
        let version = crate::cli::VERSION.to_string();
        let mut app = Self {
            state,
            settings,
            tx,
            version,
            focus: Focus::Sidebar,
            rows: Vec::new(),
            sidebar_index: 0,
            detail_index: 0,
            sessions: None,
            issues: None,
            meta: DetailMeta::default(),
            gh_status: "...".to_string(),
            pending_update: None,
            modals: Vec::new(),
            notifications: Vec::new(),
            spinner_index: 0,
            last_issue_refresh: Instant::now(),
            should_quit: false,
            issues_in_flight: std::collections::HashSet::new(),
            sessions_in_flight: std::collections::HashSet::new(),
            worktree_scans_in_flight: std::collections::HashSet::new(),
            workspace_children: std::collections::HashMap::new(),
            workspace_scans_in_flight: std::collections::HashSet::new(),
            sessions_rescan: std::collections::HashSet::new(),
            creates_in_flight: std::collections::HashMap::new(),
            resumes_in_flight: std::collections::HashMap::new(),
            resume_stale_windows: std::collections::HashMap::new(),
            resume_checks: std::collections::HashSet::new(),
            last_legacy_live_scan: None,
            worktree_rescan: std::collections::HashSet::new(),
            workspace_rescan: std::collections::HashSet::new(),
            workspace_root: None,
            workspace_worktree_labels: Vec::new(),
            missing_homes: std::collections::HashSet::new(),
            watch: watch::WatchState::default(),
            sessions_refreshing: std::collections::HashSet::new(),
            live_sessions: std::collections::HashMap::new(),
            live_scan_in_flight: false,
            exit_watches: std::collections::HashMap::new(),
            exit_watch_seq: 0,
            exits_unwatched: false,
            worktree_epochs: std::collections::HashMap::new(),
            renames_in_flight: std::collections::HashSet::new(),
            removals_in_flight: std::collections::HashSet::new(),
            quit_pending: false,
            hits: Vec::new(),
            hovered: None,
            pointer: None,
            redraw: true,
            sidebar_rect: ratatui::layout::Rect::default(),
            body_rect: ratatui::layout::Rect::default(),
            sidebar_width,
            divider_drag: false,
            divider_moved: false,
            divider_grab: None,
            divider_last_press: None,
            detail_rect: ratatui::layout::Rect::default(),
            detail_scroll: 0,
            detail_follow_focus: true,
            scrollbar: None,
            scroll_drag: None,
            collapsed: std::collections::HashSet::new(),
            self_update: true,
            input_modes: crate::terminal::InputModes::default(),
            focus_events_owned: false,
            agents: agents::Agents::default(),
            own_window_name: None,
            drawn_items: Vec::new(),
            name_input: TextInput::new(""),
            branch_input: TextInput::new(""),
            rename_target: None,
            pending_issue: None,
        };
        app.rebuild_rows();
        app
    }

    pub fn title(&self) -> String {
        format!("forestui v{}", self.version)
    }

    /// What follows the title while a newer version is pending, in the full or
    /// the `compact` wording; `None` when there is nothing to say.
    pub fn title_suffix(&self, compact: bool) -> Option<String> {
        self.pending_update
            .as_ref()
            .and_then(|status| status.title_suffix(compact))
    }

    /// Quit, unless a removal is still in flight — quitting then would orphan
    /// the git child: it finishes removing the tree on disk, but the result is
    /// never folded, so the saved config keeps a phantom entry. A second
    /// request forces the quit anyway.
    pub(super) fn request_quit(&mut self) {
        if self.removals_in_flight.is_empty() || self.quit_pending {
            self.should_quit = true;
        } else {
            self.quit_pending = true;
            self.notify(
                "Waiting for a worktree deletion to finish — press again to force quit",
                Severity::Information,
            );
        }
    }

    // ------------------------------------------------------------- notifications

    pub fn notify(&mut self, text: impl Into<String>, severity: Severity) {
        self.notifications.push(Notification {
            text: text.into(),
            severity,
            created: Instant::now(),
        });
        if self.notifications.len() > 4 {
            self.notifications.remove(0);
        }
    }

    /// Announce a state change that has just been persisted — unless it wasn't.
    ///
    /// The success toast is only true if the config write landed. A dropped
    /// write is silent otherwise, and the config deliberately loads as empty
    /// state, so the user would be told a worktree exists that vanishes on the
    /// next launch.
    pub fn notify_saved(&mut self, text: impl Into<String>) {
        match self.state.take_save_error() {
            Some(error) => self.notify(
                format!("Could not save the config: {error}"),
                Severity::Error,
            ),
            None => self.notify(text, Severity::Information),
        }
    }

    /// Report a failed write for a change that announces nothing when it works.
    fn report_save_error(&mut self) {
        if let Some(error) = self.state.take_save_error() {
            self.notify(
                format!("Could not save the config: {error}"),
                Severity::Error,
            );
        }
    }

    fn expire_notifications(&mut self) {
        self.notifications
            .retain(|n| n.created.elapsed() < NOTIFICATION_TTL);
    }

    /// The 100ms heartbeat. It earns a repaint only when something on screen
    /// actually moved — a spinner frame, a toast expiring — so an idle app
    /// paints nothing at all rather than ten frames a second.
    fn on_tick(&mut self) {
        self.spinner_index = self.spinner_index.wrapping_add(1);
        // tmux older than 3.2 has no control connection, so no window-close
        // or windows-changed notice ever arrives: there, and only there, the
        // live map is re-checked on a slow timer as it always was.
        if crate::services::tmux_control::legacy()
            && self
                .last_legacy_live_scan
                .is_none_or(|at| at.elapsed() >= LEGACY_LIVE_SCAN)
        {
            self.last_legacy_live_scan = Some(Instant::now());
            self.request_live_scan();
        }
        if self.issue_spinner_visible() || !self.sessions_refreshing.is_empty() {
            self.redraw = true;
        }

        // The relative times on screen ("11 seconds ago") have second
        // granularity, so once a second is exactly as often as they can
        // change. Repainting every tick — ten times a second — kept the
        // terminal busy for content that mostly cannot differ; repainting
        // never leaves them frozen at whatever the last keypress showed.
        if self.spinner_index.is_multiple_of(10) {
            self.redraw = true;
        }

        let before = self.notifications.len();
        self.expire_notifications();
        if self.notifications.len() != before {
            self.redraw = true;
        }

        if let Some(modal) = self.modals.last_mut()
            && modal.tick()
        {
            self.redraw = true;
        }

        self.watch_tick();
        // Worktrees, sessions and live sessions are not re-checked here: their
        // folders are watched (`app/watch.rs`), and what a watch can miss the
        // reconcile on focus return catches (issue #74 D19–D20).

        if self.last_issue_refresh.elapsed() >= ISSUE_REFRESH_INTERVAL {
            self.last_issue_refresh = Instant::now();
            // Only while a repository pane is actually showing its issues —
            // refreshing under a worktree pane would churn subprocesses (and
            // destroy a warm cache) for content that is not on screen.
            if self.state.selection.is_repository()
                && let Some(repo) = self.state.selected_repository()
            {
                // Invalidate only the repository being refreshed. Nuking the
                // whole cache here made the next selection change on every
                // other repository a guaranteed cold miss — spinner included.
                let path = repo.source_path.clone();
                github::invalidate_cache(&path);
                // No repaint yet: nothing changes on screen until the result
                // arrives, and that event pays for its own.
                self.fetch_issues();
            }
        }
    }

    // ------------------------------------------------------------------- events

    pub fn handle_event(&mut self, event: AppEvent) {
        // Asked beforehand rather than cleared afterwards, so that a batch of
        // [Notify, Moved] still repaints: a no-op move must never cancel a
        // repaint some other event in the same drain already earned.
        if !event.repaints_itself() {
            self.redraw = true;
        }
        match event {
            AppEvent::Term(term_event) => self.handle_term_event(term_event),
            AppEvent::Tick => self.on_tick(),
            AppEvent::WorkspaceScanned { id, children } => {
                self.fold_workspace_scanned(id, children)
            }
            AppEvent::WorkspaceScanFailed { id } => self.fold_workspace_scan_failed(id),
            AppEvent::Fs(paths) => self.fold_fs(paths),
            AppEvent::ResumeChecked(check) => self.fold_resume_checked(*check),
            AppEvent::FsLost(reason) => self.fold_fs_lost(reason),
            AppEvent::WatchPlan(plan, resync) => self.fold_watch_plan(*plan, resync),
            AppEvent::GitCommonDir { repo_id, dir } => self.fold_git_common_dir(repo_id, dir),
            AppEvent::Agents(event) => self.agents_event(event),
            AppEvent::GhStatus(status, username) => {
                self.gh_status = status.display(username.as_deref());
            }
            AppEvent::SessionRefreshed { path, id, session } => {
                self.fold_session_refreshed(path, id, *session)
            }
            AppEvent::Sessions { path, sessions } => self.fold_sessions(path, sessions),
            AppEvent::LiveSessions { sessions } => self.fold_live_sessions(sessions),
            AppEvent::ClaudeExited { pid, watch } => self.fold_claude_exited(pid, watch),
            AppEvent::SessionDeleted {
                path,
                session_id,
                title,
                result,
            } => self.fold_session_deleted(path, session_id, title, result),
            AppEvent::SessionRenamed {
                path,
                session_id,
                session,
                result,
            } => self.fold_session_renamed(path, session_id, *session, result),
            AppEvent::Issues { path, issues } => self.fold_issues(path, issues),
            AppEvent::Meta(meta) => self.fold_meta(*meta),
            AppEvent::Branches {
                repo_id,
                branches,
                remotes,
                current_branch,
                target,
            } => self.on_branches(repo_id, branches, remotes, current_branch, target),
            AppEvent::FetchFailed(error) => self.fold_fetch_failed(error),
            AppEvent::Notify(text, severity) => self.notify(text, severity),
            AppEvent::UpdateChecked(status) => self.apply_update_status(status),
            AppEvent::WorktreeCreateEnded { repo_id } => self.fold_worktree_create_ended(repo_id),
            AppEvent::WorktreeAdded { repo_id, worktree } => {
                self.fold_worktree_added(repo_id, *worktree)
            }
            AppEvent::WorktreesScanned {
                repo_id,
                epoch,
                listed,
            } => self.fold_worktrees_scanned(repo_id, epoch, listed),
            AppEvent::WorktreeRenamed {
                worktree_id,
                name,
                path,
            } => self.fold_worktree_renamed(worktree_id, name, path),
            AppEvent::WorktreeBranchRenamed {
                worktree_id,
                branch,
            } => self.fold_worktree_branch_renamed(worktree_id, branch),
            AppEvent::WorktreeRemoveResult {
                worktree_id,
                outcome,
            } => self.on_worktree_remove_result(worktree_id, outcome),
            AppEvent::WorktreeRenameAborted { worktree_id } => {
                self.renames_in_flight.remove(&worktree_id);
            }
            AppEvent::ReloadDetail => self.reload_detail(),
        }
    }

    fn handle_term_event(&mut self, event: ratatui::crossterm::event::Event) {
        use ratatui::crossterm::event::{Event, KeyEventKind};
        match event {
            Event::Key(key) if key.kind == KeyEventKind::Press => self.handle_key(key),
            Event::Mouse(mouse) => self.handle_mouse(mouse),
            // tmux focus-events let the app refresh when the user comes back —
            // which is exactly when an agent in another window may have
            // created or removed a worktree.
            Event::FocusGained => {
                // Not `reload_detail`: that is for a *new* selection and resets
                // the focus index and scroll, which would yank the pane out
                // from under someone who just switched back to the window.
                self.reconcile_on_return();
            }
            _ => {}
        }
    }

    /// Handle everything already queued, and report how many events that was.
    ///
    /// The loop draws once per iteration, so without this a burst — a tick plus
    /// a click's press and release, or several background results landing
    /// together — repaints the screen once per event. That reads as the whole
    /// app flickering for a single user action.
    pub fn drain(&mut self, rx: &mut tokio::sync::mpsc::UnboundedReceiver<AppEvent>) -> usize {
        let mut handled = 0;
        while let Ok(queued) = rx.try_recv() {
            self.handle_event(queued);
            handled += 1;
            if self.should_quit {
                break;
            }
        }
        handled
    }
}

#[cfg(test)]
pub(crate) mod test_support {
    use super::*;
    use crate::models::{Repository, Selection, Worktree};
    use crate::services::git;

    /// An app backed by a throwaway forest directory, with one repository that
    /// has two active worktrees and one archived worktree.
    fn fixture(settings: Settings) -> (tempfile::TempDir, App) {
        let dir = tempfile::tempdir().expect("tempdir");
        let mut state = AppState::load_from(dir.path().join(".forestui-config.json"));

        let repo = Repository::new(
            "demo".into(),
            dir.path().join("demo").to_string_lossy().to_string(),
        );
        let repo_id = repo.id;
        state.add_repository(repo);

        for name in ["alpha", "beta"] {
            let worktree = Worktree::new(
                name.into(),
                format!("feat/{name}"),
                dir.path()
                    .join("forest")
                    .join(name)
                    .to_string_lossy()
                    .to_string(),
            );
            state.add_worktree(repo_id, worktree);
        }
        let archived = Worktree::new(
            "old".into(),
            "feat/old".into(),
            dir.path()
                .join("forest")
                .join("old")
                .to_string_lossy()
                .to_string(),
        );
        let archived_id = archived.id;
        state.add_worktree(repo_id, archived);
        state.set_archived(archived_id, true);
        state.selection = Selection::Repository(repo_id);

        // A bare channel: `event::start` would add a detached stdin-polling
        // thread per test. Dropping the receiver is fine — sends are
        // best-effort and no test reads events back.
        let (tx, _rx) = crate::event::test_channel();
        let app = App::with_state(tx, state, settings);
        (dir, app)
    }

    /// [`app_with_fixture`] with explicit settings, for tests that need a
    /// non-default configuration (a saved theme, a branch prefix).
    pub fn app_with_settings(settings: Settings) -> (tempfile::TempDir, App) {
        fixture(settings)
    }

    pub fn app_with_fixture() -> (tempfile::TempDir, App) {
        fixture(Settings::default())
    }

    pub fn key(code: ratatui::crossterm::event::KeyCode) -> ratatui::crossterm::event::KeyEvent {
        use ratatui::crossterm::event::{KeyEvent, KeyEventKind, KeyEventState, KeyModifiers};
        KeyEvent {
            code,
            modifiers: KeyModifiers::NONE,
            kind: KeyEventKind::Press,
            state: KeyEventState::NONE,
        }
    }

    /// The same key with `Ctrl` held — what a pane is handed when tmux sends
    /// the prefix through, and what the app must not act on.
    pub fn ctrl(code: ratatui::crossterm::event::KeyCode) -> ratatui::crossterm::event::KeyEvent {
        use ratatui::crossterm::event::KeyModifiers;
        ratatui::crossterm::event::KeyEvent {
            modifiers: KeyModifiers::CONTROL,
            ..key(code)
        }
    }

    /// A scan result stamped with the repository's *current* epoch, the way a
    /// listing that raced nothing would arrive.
    pub fn scanned(app: &App, repo_id: Uuid, listed: Vec<git::WorktreeInfo>) -> AppEvent {
        AppEvent::WorktreesScanned {
            repo_id,
            epoch: app.worktree_epoch(repo_id),
            listed: Some(listed),
        }
    }

    /// What `git worktree list` would print for the fixture repository: the
    /// main checkout first, then every tracked worktree, plus `extra` paths.
    pub fn scan_listing(app: &App, extra: &[(&std::path::Path, &str)]) -> Vec<git::WorktreeInfo> {
        let repo = &app.state.repositories()[0];
        let mut listed = vec![git::WorktreeInfo {
            path: repo.source_path.clone(),
            head: "abc123".into(),
            branch: Some("main".into()),
        }];
        listed.extend(repo.worktrees.iter().map(|w| git::WorktreeInfo {
            path: w.path.clone(),
            head: "abc123".into(),
            branch: Some(w.branch.clone()),
        }));
        listed.extend(extra.iter().map(|(path, branch)| git::WorktreeInfo {
            path: path.to_string_lossy().to_string(),
            head: "abc123".into(),
            branch: Some((*branch).to_string()),
        }));
        listed
    }

    /// A minimal session card for the refresh tests.
    pub fn a_session(id: &str) -> ClaudeSession {
        ClaudeSession {
            id: id.to_string(),
            title: format!("session {id}"),
            custom_title: None,
            recent_turns: Vec::new(),
            last_timestamp: chrono::Utc::now(),
            message_count: 1,
            git_branch: None,
            tokens: Default::default(),
            model: None,
            cwd: None,
        }
    }

    pub fn a_live_window(session_id: &str) -> crate::services::live::LiveSession {
        crate::services::live::LiveSession::new(
            session_id,
            crate::services::live::LivePlace::Window {
                window_id: "@7".into(),
                window_name: "claude:demo:wt".into(),
            },
        )
    }

    pub fn a_live_elsewhere(session_id: &str, pid: u32) -> crate::services::live::LiveSession {
        crate::services::live::LiveSession::new(
            session_id,
            crate::services::live::LivePlace::Elsewhere { pid },
        )
    }

    /// What the renderer does each frame: snapshot the drawn items that
    /// activation resolves against.
    pub fn snapshot_drawn(app: &mut App) {
        app.drawn_items = detail::drawn(&detail::content(app));
    }

    pub fn click(column: u16, row: u16) -> ratatui::crossterm::event::MouseEvent {
        use ratatui::crossterm::event::{KeyModifiers, MouseButton, MouseEvent, MouseEventKind};
        MouseEvent {
            kind: MouseEventKind::Down(MouseButton::Left),
            column,
            row,
            modifiers: KeyModifiers::NONE,
        }
    }

    pub fn rect(x: u16, y: u16, width: u16, height: u16) -> ratatui::layout::Rect {
        ratatui::layout::Rect {
            x,
            y,
            width,
            height,
        }
    }

    pub fn wheel(column: u16, row: u16) -> ratatui::crossterm::event::MouseEvent {
        use ratatui::crossterm::event::{KeyModifiers, MouseEvent, MouseEventKind};
        MouseEvent {
            kind: MouseEventKind::ScrollDown,
            column,
            row,
            modifiers: KeyModifiers::NONE,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::test_support::{app_with_fixture, key};
    use super::*;
    use crate::models::Repository;
    use ratatui::crossterm::event::KeyCode;

    #[tokio::test]
    async fn focus_return_kicks_a_sweep_and_the_tick_does_not() {
        let (_dir, mut app) = app_with_fixture();

        app.handle_event(AppEvent::Term(
            ratatui::crossterm::event::Event::FocusGained,
        ));
        assert!(
            !app.worktree_scans_in_flight.is_empty(),
            "focus return did not start a scan"
        );

        // No periodic sweep any more: git's admin folders are watched.
        app.worktree_scans_in_flight.clear();
        for _ in 0..400 {
            app.handle_event(AppEvent::Tick);
        }
        assert!(
            app.worktree_scans_in_flight.is_empty(),
            "the tick must not sweep worktrees"
        );
    }

    #[tokio::test]
    async fn a_burst_of_events_is_handled_before_one_repaint() {
        // The draw loop redraws once per iteration, so everything already
        // queued has to be consumed in a single pass or a click repaints the
        // screen several times over — which is what flickering looked like.
        let dir = tempfile::tempdir().expect("tempdir");
        let mut state = AppState::load_from(dir.path().join(".forestui-config.json"));
        state.add_repository(Repository::new("demo".into(), "/tmp/demo".into()));

        let (tx, mut rx) = crate::event::start();
        let mut app = App::with_state(tx.clone(), state, Settings::default());

        for _ in 0..5 {
            tx.info("burst");
        }
        // Let the sends land in the channel before draining.
        tokio::time::sleep(Duration::from_millis(50)).await;

        let handled = app.drain(&mut rx);
        assert!(handled >= 5, "drained only {handled} events");
        assert!(rx.try_recv().is_err(), "events left queued after draining");
    }

    /// Ticks arrive ten times a second; an idle frame must not repaint on them,
    /// or the app keeps the terminal permanently busy doing nothing.
    #[tokio::test]
    async fn an_idle_tick_does_not_repaint() {
        let (_dir, mut app) = app_with_fixture();
        // A worktree selection has no spinner on screen.
        app.handle_key(key(KeyCode::Down));
        app.sessions = Some(Vec::new());
        app.spinner_index = 0;

        // Nine idle ticks paint nothing; the tenth refreshes the on-screen
        // relative times, which have second granularity.
        for tick in 1..=10 {
            app.redraw = false;
            app.handle_event(AppEvent::Tick);
            if tick < 10 {
                assert!(!app.redraw, "idle tick {tick} repainted the app");
            } else {
                assert!(app.redraw, "the once-a-second refresh never fired");
            }
        }
    }

    /// While the issue spinner is on screen the tick is what animates it.
    #[tokio::test]
    async fn a_tick_repaints_while_the_issue_spinner_is_visible() {
        let (_dir, mut app) = app_with_fixture();
        assert!(app.state.selection.is_repository());
        app.issues = None;
        app.redraw = false;

        app.handle_event(AppEvent::Tick);
        assert!(app.redraw, "the spinner froze");

        // Once the issues have landed there is nothing animating. Away from
        // the whole-second boundary, a loaded pane paints nothing.
        app.issues = Some(Vec::new());
        app.sessions = Some(Vec::new());
        app.notifications.clear();
        app.spinner_index = 1;
        app.redraw = false;
        app.handle_event(AppEvent::Tick);
        assert!(!app.redraw, "a loaded pane repainted on the tick");
    }

    /// A toast leaving the screen is a frame change, and the tick that expires
    /// it has to pay for the repaint.
    #[tokio::test]
    async fn a_tick_repaints_when_a_notification_expires() {
        let (_dir, mut app) = app_with_fixture();
        app.handle_key(key(KeyCode::Down));
        app.sessions = Some(Vec::new());
        app.notifications.push(Notification {
            text: "old".into(),
            severity: Severity::Information,
            created: Instant::now() - NOTIFICATION_TTL - Duration::from_secs(1),
        });
        app.redraw = false;

        app.handle_event(AppEvent::Tick);
        assert!(app.notifications.is_empty());
        assert!(app.redraw, "the expired toast was left on screen");
    }
}
