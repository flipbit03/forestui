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
mod resume;
mod scan_queue;
mod sessions;
mod sidebar;
mod startup;
pub(crate) mod watch;
mod windows;
mod workspaces;
mod worktrees;

pub use detail::{Action, DetailItem, Field};
pub use keys::bindings_for;
pub use mouse::{
    Direction, Divider, Frame, HitTarget, ModalClick, ScrollbarGeom, sidebar_width_for,
};
pub use pane::{Pane, RenameFields};
use resume::Resumes;
use scan_queue::ScanQueue;
pub use sessions::Live;
pub use sidebar::SidebarRow;
use worktrees::WorktreeChanges;

use crate::event::{AppEvent, DetailMeta, EventTx, Severity};
use crate::modal::Modal;
use crate::models::{ClaudeSession, GitHubIssue, Settings};
use crate::services::config_file::ConfigFile;
use crate::services::{github, settings as settings_service};
use crate::state::AppState;
use std::collections::{HashMap, HashSet};
use std::time::{Duration, Instant};
use uuid::Uuid;

/// How long a notification stays on screen.
pub const NOTIFICATION_TTL: Duration = Duration::from_secs(5);
pub const ISSUE_REFRESH_INTERVAL: Duration = Duration::from_secs(300);
/// The longest a session's Resume shuts out a second one; see
/// [`Resumes`]. The hold normally ends sooner, the moment the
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

/// Every kind of background scan, each at most one at a time per target.
#[derive(Debug, Default)]
struct Scans {
    /// The sessions of a folder, by its path.
    sessions: ScanQueue<String>,
    /// `git worktree list`, by repository. These also wait while forestui
    /// itself is creating a worktree there ([`WorktreeChanges`]).
    worktrees: ScanQueue<Uuid>,
    /// A workspace's folder.
    workspaces: ScanQueue<Uuid>,
    /// Where every Claude session on the machine runs.
    live: ScanQueue<()>,
    /// Repositories with an issue fetch already running, by path. Selection
    /// changes arrive far faster than the subprocess chain behind the panel;
    /// without the guard, bouncing across the sidebar stacks concurrent
    /// duplicate fetches for identical results. Nothing is owed to a dropped
    /// one: issues have their own refresh interval.
    issues: HashSet<String>,
    /// Session ids being re-read right now. Each one draws a spinner on its own
    /// card, so a slow transcript is visibly working rather than silently old.
    cards: HashSet<String>,
}

pub struct App {
    pub state: AppState,
    pub settings: Settings,
    settings_file: ConfigFile,
    /// What loading the settings has to tell the user, until the UI is up.
    settings_notice: Option<String>,
    tx: EventTx,
    version: String,

    pub focus: Focus,
    pub rows: Vec<SidebarRow>,
    pub sidebar_index: usize,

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
    pending_update: Option<crate::version_check::UpdateStatus>,
    pub modals: Vec<Modal>,
    pub notifications: Vec<Notification>,
    spinner_index: usize,
    last_issue_refresh: Instant,
    pub should_quit: bool,
    /// The background scans running and owed.
    scans: Scans,
    /// Each workspace's child repositories from its last scan (issue #74
    /// D12); absent while the first scan runs.
    workspace_children: HashMap<Uuid, Vec<String>>,
    /// What forestui itself is changing about worktrees.
    worktrees: WorktreeChanges,
    /// The user's window requests on their way to tmux.
    windows: windows::WindowQueue,
    /// The sessions being resumed.
    resumes: Resumes,
    /// For the selected workspace: its resolved root, and the listed
    /// sessions whose folder no longer exists — worked out when the list
    /// changes, never while drawing, which must not touch the disk.
    workspace_root: Option<std::path::PathBuf>,
    /// The selected workspace's repository worktrees, resolved the way
    /// Claude records a `cwd`, with the label their cards carry (`api:feat`).
    /// Worked out on selection so drawing never touches the disk.
    workspace_worktree_labels: Vec<(std::path::PathBuf, String)>,
    missing_homes: HashSet<String>,
    /// The filesystem watcher and what it watches (`app/watch.rs`).
    watch: watch::WatchState,
    /// Where every Claude session runs.
    pub live: Live,
    /// What to call forestui's own tmux window, applied once the tmux
    /// connection is up.
    pub own_window_name: Option<String>,
    /// The agent status engine: what every Claude session is doing, and what
    /// tmux and the panes show for it (see `app/agents.rs`).
    pub agents: agents::Agents,
    /// Quit was requested while a removal or a window was in flight; honoured
    /// when the last one folds. A second request quits immediately.
    quit_pending: bool,

    /// What the last frame drew, for the mouse.
    pub frame: Frame,
    /// Set by anything that changes what the next frame looks like. Pointer
    /// motion that does not change `hovered` leaves it alone, which is what
    /// keeps a moving mouse from repainting the app on every report.
    pub redraw: bool,

    /// The border between the panes, and the sidebar width it sets.
    pub divider: Divider,
    /// The detail pane's cursor, scroll and last drawn controls.
    pub pane: Pane,
    /// Repositories folded shut in the sidebar.
    collapsed: HashSet<Uuid>,
    /// Whether to check for a newer release at startup; `--no-self-update`
    /// clears it.
    pub self_update: bool,
    /// Which optional terminal input modes this run asked for; `--no-hover`
    /// and `--no-focus-events` narrow it.
    pub input_modes: crate::terminal::InputModes,
    /// Whether *this* run turned tmux's server-wide `focus-events` on, and so
    /// has to turn it off again on the way out.
    focus_events_owned: bool,

    pub rename: RenameFields,
    /// Issue whose modal is waiting on a branch list to finish loading.
    /// The issue a Create-WT click captured, held across the branch load.
    pending_issue: Option<crate::models::GitHubIssue>,
}

impl App {
    pub fn new(tx: EventTx, version: String) -> Self {
        let state = AppState::load();
        let settings = settings_service::load_settings();
        let mut app = Self::with_state(tx, state, settings.data);
        app.settings_file = settings.file;
        app.settings_notice = settings.notice;
        app.version = version;
        app
    }

    /// Build an app around explicit state instead of reading disk.
    pub fn with_state(tx: EventTx, state: AppState, settings: Settings) -> Self {
        let sidebar_width = settings.sidebar_width;
        let windows = windows::WindowQueue::start(tx.clone());
        // The renderers read the active theme from the global; activate the
        // saved one before the first frame so launch never flashes the default.
        // `theme_name` carries the chosen slug — not `theme`, the inert
        // System/Dark/Light key older files still carry, which once silently
        // reset every launch to the default palette.
        crate::theme::set_active(&settings.theme_name);
        let version = crate::version::VERSION.to_string();
        let mut app = Self {
            state,
            settings,
            settings_file: settings_service::settings_file(),
            settings_notice: None,
            tx,
            version,
            focus: Focus::Sidebar,
            rows: Vec::new(),
            sidebar_index: 0,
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
            scans: Scans::default(),
            workspace_children: HashMap::new(),
            workspace_root: None,
            workspace_worktree_labels: Vec::new(),
            missing_homes: HashSet::new(),
            watch: watch::WatchState::default(),
            quit_pending: false,
            redraw: true,
            divider: Divider::new(sidebar_width),
            pane: Pane::default(),
            frame: Frame::default(),
            rename: RenameFields::default(),
            worktrees: WorktreeChanges::default(),
            windows,
            resumes: Resumes::default(),
            live: Live::default(),
            collapsed: HashSet::new(),
            self_update: true,
            input_modes: crate::terminal::InputModes::default(),
            focus_events_owned: false,
            agents: agents::Agents::default(),
            own_window_name: None,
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

    /// Quit, unless something is still under way that quitting would cut
    /// short. A second request forces the quit anyway.
    ///
    /// - A removal: quitting would orphan the git child. It finishes removing
    ///   the tree on disk, but the result is never folded, so the saved config
    ///   keeps a phantom entry.
    /// - A window: what was asked for before the quit still happens — a resume
    ///   whose check still runs included — and an opened window gets its tag.
    ///   Normally that is milliseconds.
    /// - A session deletion, which the user confirmed.
    pub(super) fn request_quit(&mut self) {
        let waiting_for = if self.worktrees.any_removing() {
            "a worktree deletion"
        } else if self.windows.is_idle() {
            "a session check"
        } else {
            "a tmux window"
        };
        if self.quit_pending {
            self.should_quit = true;
            return;
        }
        self.quit_pending = true;
        self.quit_if_settled();
        if !self.should_quit {
            self.notify(
                format!("Waiting for {waiting_for} to finish — press again to force quit"),
                Severity::Information,
            );
        }
    }

    /// Honour a pending quit once nothing holds it any more.
    fn quit_if_settled(&mut self) {
        let settled =
            !self.worktrees.any_removing() && self.windows.is_idle() && !self.resumes.any_checks();
        if self.quit_pending && settled {
            self.should_quit = true;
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

    /// Write the settings file. Unit tests change settings too, and must never
    /// write the real one.
    fn save_settings(&mut self) -> std::io::Result<()> {
        if cfg!(test) {
            return Ok(());
        }
        self.settings_file.save(&self.settings)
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
                .live
                .last_legacy_scan
                .is_none_or(|at| at.elapsed() >= LEGACY_LIVE_SCAN)
        {
            self.live.last_legacy_scan = Some(Instant::now());
            self.request_live_scan();
        }
        if self.issue_spinner_visible() || !self.scans.cards.is_empty() {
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
            AppEvent::WindowDone(outcome) => self.fold_window_done(outcome),
            AppEvent::WindowLate { request, window } => self.fold_window_late(&request, window),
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
                self.worktrees.end_rename(&worktree_id);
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
        app.pane.drawn = detail::drawn(&detail::content(app));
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
            !app.scans.worktrees.is_idle(),
            "focus return did not start a scan"
        );

        // No periodic sweep any more: git's admin folders are watched.
        app.scans.worktrees.forget_running();
        for _ in 0..400 {
            app.handle_event(AppEvent::Tick);
        }
        assert!(
            app.scans.worktrees.is_idle(),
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
