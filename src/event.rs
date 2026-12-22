//! The single event channel that drives the app.
//!
//! Terminal input arrives from a blocking reader thread; background work
//! (git, gh, session scanning) arrives from tokio tasks.
//! Everything lands in one `mpsc::UnboundedReceiver<AppEvent>`, so the main loop
//! stays a plain `while let Some(event) = rx.recv().await`.

use crate::agent_status::{Indicator, Screen};
pub use crate::models::Severity;
use crate::models::{ClaudeSession, GitHubIssue, Worktree};
use crate::services::github::AuthStatus;
use crate::services::tmux_control::Notice;
use crate::services::tmux_view::TmuxView;
use chrono::{DateTime, Utc};
use ratatui::crossterm::event::{self, Event, MouseEventKind};
use std::collections::HashSet;
use std::time::{Duration, Instant};
use tokio::sync::mpsc::{UnboundedReceiver, UnboundedSender, unbounded_channel};
use uuid::Uuid;

/// Background results and tmux events for the agent status engine
/// (`app/agents.rs`).
#[derive(Debug)]
pub enum AgentEvent {
    /// The engine's own 50ms clock (see [`start`]).
    Tick,
    /// The control connection was made anew, or not: its generation, and the
    /// window forestui's pane is in.
    Connected(Option<(u64, Option<String>)>),
    /// Something tmux pushed over the control connection.
    Tmux(Notice),
    /// Who is looking at what, freshly read — on the connection with this
    /// generation (a read that outlived its connection is dropped).
    View(Box<TmuxView>, u64),
    /// What a previous run left on this session's windows: windows carrying
    /// forestui's formats, the tags of the windows forestui opened, and
    /// unseen flags to restore.
    Seed {
        managed: Vec<String>,
        tags: Vec<(String, String)>,
        unseen: Vec<(String, Indicator)>,
        generation: u64,
    },
    /// The windows that exist on forestui's session, read after a close
    /// notice, as of `asked` — `None` when the read failed, which is not
    /// "nothing exists".
    Windows {
        existing: Option<HashSet<String>>,
        asked: Instant,
        generation: u64,
    },
    /// Screen checks: per session, what its pane shows (`None` when the pane
    /// did not look like Claude's) and a digest of the pane's text, to tell a
    /// pane still being written to from one that went still.
    Screens(Vec<(String, Option<Screen>, u64)>, u64),
}

/// Where a freshly loaded branch list should go.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BranchTarget {
    AddWorktree,
    CreateFromIssue,
    /// Refresh of the branch list inside an already-open modal, after a fetch.
    RefetchOpenModal,
}

/// Header data for the detail pane, loaded in the background.
#[derive(Debug, Clone, Default)]
pub struct DetailMeta {
    pub path: String,
    pub branch: Option<String>,
    pub commit_hash: Option<String>,
    pub commit_time: Option<DateTime<Utc>>,
    pub has_remote: bool,
    pub path_exists: bool,
}

/// A resume waiting on the first-hand check of whether its session is
/// already running (`live::session_place`, run off the loop).
#[derive(Debug, Clone)]
pub struct ResumeCheck {
    /// What the check found: `None` — it could not run; `Some(None)` — no
    /// process runs the session; `Some(Some(place))` — one does, there.
    pub found: Option<Option<crate::services::live::LivePlace>>,
    /// Where the session resumes (its own folder), and how.
    pub home: String,
    pub session_id: String,
    pub yolo: bool,
    pub custom_button: Option<crate::models::CustomClaudeButton>,
    pub seed: Option<String>,
}

#[derive(Debug)]
pub enum AppEvent {
    /// A raw terminal event (key, resize, focus, mouse).
    Term(Event),
    /// Periodic tick, used for spinner animation and notification expiry.
    Tick,
    /// `gh auth status` finished.
    GhStatus(AuthStatus, Option<String>),
    /// One transcript was re-read. Carries its id so the fold can replace that
    /// card alone, and `None` when the session no longer exists.
    SessionRefreshed {
        path: String,
        id: String,
        session: Box<Option<ClaudeSession>>,
    },
    /// Claude sessions for a path finished loading. `None` means the scan
    /// failed (a panicked blocking task) — the fold must release its in-flight
    /// guard but keep whatever content is already on screen rather than
    /// overwriting it with an authoritative-looking empty list.
    Sessions {
        path: String,
        sessions: Option<Vec<ClaudeSession>>,
    },
    /// The live scan finished: where every Claude session on the machine is
    /// running right now — every claude process and the session it runs. A
    /// snapshot of the whole view, so the fold replaces rather than merges —
    /// a session that ended simply stops being listed.
    ///
    /// `None` is a scan that could not be taken (`ps` or tmux would not
    /// answer): the fold keeps the map it has rather than read every session
    /// as stopped — which would offer to start a second Claude on each.
    LiveSessions {
        sessions: Option<Vec<crate::services::live::LiveSession>>,
    },
    /// A live claude process exited (`services/pid_watch.rs`): the live map
    /// is stale until the next scan.
    ClaudeExited {
        pid: u32,
        /// Which watch fired (see `Live::exit_watches`).
        watch: u64,
    },
    /// A transcript deletion finished. Folded on the main loop so the list,
    /// the pin state and the toast all change together.
    SessionDeleted {
        path: String,
        session_id: String,
        title: String,
        result: Result<(), String>,
    },
    /// A stopped session's transcript was renamed on disk. Carries the re-read
    /// session so the card updates in the same fold that announces it.
    SessionRenamed {
        path: String,
        session_id: String,
        session: Box<Option<ClaudeSession>>,
        result: Result<(), String>,
    },
    /// A workspace's folder was checked: whether it exists, and its direct
    /// children that hold a git repository (issue #74 D12, D18). `None`
    /// children means the folder is missing.
    WorkspaceScanned {
        id: Uuid,
        children: Option<Vec<String>>,
    },
    /// A workspace check could not run (its task failed): release the guard
    /// and change nothing.
    WorkspaceScanFailed { id: Uuid },
    /// The resume guard's liveness check answered.
    ResumeChecked(Box<ResumeCheck>),
    /// Something changed on disk under a watched folder (issue #74 D19);
    /// the fold works out what to refresh.
    Fs(Vec<std::path::PathBuf>),
    /// The watcher lost events (an overflowed queue) or reported an error,
    /// with the error if there was one: what changed is unknown, so the fold
    /// reconciles everything.
    FsLost(Option<String>),
    /// The folders to watch were worked out off the loop; the bool asks for
    /// every watch to be dropped and re-added (a reconcile).
    WatchPlan(Box<crate::services::watch_plan::Plan>, bool),
    /// A repository's git common dir was resolved, for its watches.
    GitCommonDir {
        repo_id: Uuid,
        dir: Option<std::path::PathBuf>,
    },
    /// GitHub issues for a repository finished loading.
    Issues {
        path: String,
        issues: Vec<GitHubIssue>,
    },
    /// Detail-pane header data finished loading.
    Meta(Box<DetailMeta>),
    /// Branch and remote lists finished loading.
    Branches {
        repo_id: Uuid,
        branches: Vec<String>,
        remotes: Vec<String>,
        current_branch: String,
        target: BranchTarget,
    },
    /// A background fetch inside the create-from-issue modal failed.
    FetchFailed(String),
    /// Show a transient message.
    Notify(String, Severity),
    /// The startup update check concluded. Folded on the main loop rather
    /// than turned into a toast by the task, because a newer version is
    /// sticky state — the title bar carries it until the process restarts.
    UpdateChecked(crate::version_check::UpdateStatus),
    /// A background task finished creating a worktree. The entry is folded into
    /// state on the main loop — background tasks never write the config file
    /// themselves, so there is exactly one writer and a user action mid-flight
    /// cannot clobber a task's save (or the other way around).
    WorktreeAdded {
        repo_id: Uuid,
        worktree: Box<Worktree>,
    },
    /// forestui's own worktree create for this repository ended, either way
    /// (sent after `WorktreeAdded` when it succeeded). Releases the hold on
    /// the repository's scans.
    WorktreeCreateEnded { repo_id: Uuid },
    /// A `git worktree list` scan finished; the fold reconciles the config
    /// against it (git is the source of truth for which worktrees exist).
    /// `None` means git itself failed — the fold releases the in-flight guard
    /// and keeps state untouched, because "could not list" must never read as
    /// "there are none" and prune every tracked worktree.
    /// Single-writer for the same reason as [`AppEvent::WorktreeAdded`].
    ///
    /// `epoch` is the repository's mutation counter at the moment the scan
    /// was spawned. A create, remove, or rename folding while git ran bumps
    /// the counter, and the fold discards a mismatched result: that listing
    /// describes a state the config has already moved past, and reconciling
    /// against it would revert the newer change.
    WorktreesScanned {
        repo_id: Uuid,
        epoch: u64,
        listed: Option<Vec<crate::services::git::WorktreeInfo>>,
    },
    /// A rename task ended without renaming (the target existed, or the move
    /// itself failed). Exists so the fold can release the rename's
    /// reconcile-protection; the error itself was already notified.
    WorktreeRenameAborted { worktree_id: Uuid },
    /// A worktree's directory was renamed on disk; fold the new name and path
    /// into state. Single-writer for the same reason as
    /// [`AppEvent::WorktreeAdded`].
    WorktreeRenamed {
        worktree_id: Uuid,
        name: String,
        path: String,
    },
    /// A worktree's branch was renamed by git. Folded only on success: the
    /// config used to take the new name before `git branch -m` ran and keep it
    /// when the rename failed, leaving a branch recorded that does not exist.
    WorktreeBranchRenamed { worktree_id: Uuid, branch: String },
    /// A worktree removal attempt finished. Success is folded into state on
    /// the main loop (single-writer, same reason as [`AppEvent::WorktreeAdded`]);
    /// a dirty refusal opens the second confirmation; an error surfaces git's
    /// message and leaves the entry in place.
    WorktreeRemoveResult {
        worktree_id: Uuid,
        outcome: Result<crate::services::git::RemoveOutcome, String>,
    },
    /// The oldest of the user's window requests was carried out, or not
    /// (`app/windows.rs`).
    WindowDone(crate::services::windows::WindowOutcome),
    /// tmux answered a request to open a window after it was given up on: the
    /// window's id, or why there is none.
    WindowLate {
        request: crate::services::windows::WindowRequest,
        window: Result<String, crate::services::tmux_control::Failure>,
    },
    /// Reload the detail pane only.
    ReloadDetail,
    /// The agent status engine's background results and tmux's own events.
    Agents(AgentEvent),
}

impl AppEvent {
    /// Whether the event leaves the frame alone unless its own handling asks
    /// for a repaint (`App::redraw`). Everything else repaints by arriving.
    ///
    /// Every variant is listed on purpose: a new event has to make the choice.
    /// Ticks arrive ten times a second, and a scan almost always finds
    /// nothing, so repainting an idle frame for each would keep the terminal
    /// permanently busy. An event that says `true` here and forgets to set
    /// `redraw` when it did change something leaves a stale screen.
    pub fn repaints_itself(&self) -> bool {
        match self {
            // Pointer motion, held button or not, may well leave the frame
            // identical; the mouse handler marks it dirty when it acts.
            // Every other terminal event repaints.
            AppEvent::Term(event) => matches!(
                event,
                Event::Mouse(mouse)
                    if matches!(mouse.kind, MouseEventKind::Moved | MouseEventKind::Drag(_))
            ),
            AppEvent::Tick
            | AppEvent::Sessions { .. }
            | AppEvent::LiveSessions { .. }
            | AppEvent::ClaudeExited { .. }
            | AppEvent::WorkspaceScanned { .. }
            | AppEvent::WorkspaceScanFailed { .. }
            | AppEvent::Fs(_)
            | AppEvent::FsLost(_)
            | AppEvent::WatchPlan(..)
            | AppEvent::GitCommonDir { .. }
            | AppEvent::WorktreesScanned { .. }
            | AppEvent::Agents(_) => true,
            AppEvent::GhStatus(..)
            | AppEvent::SessionRefreshed { .. }
            | AppEvent::SessionDeleted { .. }
            | AppEvent::SessionRenamed { .. }
            | AppEvent::ResumeChecked(_)
            | AppEvent::WindowDone(_)
            | AppEvent::WindowLate { .. }
            | AppEvent::Issues { .. }
            | AppEvent::Meta(_)
            | AppEvent::Branches { .. }
            | AppEvent::FetchFailed(_)
            | AppEvent::Notify(..)
            | AppEvent::UpdateChecked(_)
            | AppEvent::WorktreeAdded { .. }
            | AppEvent::WorktreeCreateEnded { .. }
            | AppEvent::WorktreeRenameAborted { .. }
            | AppEvent::WorktreeRenamed { .. }
            | AppEvent::WorktreeBranchRenamed { .. }
            | AppEvent::WorktreeRemoveResult { .. }
            | AppEvent::ReloadDetail => false,
        }
    }
}

/// Clonable handle used by background tasks to push events back to the loop.
#[derive(Clone)]
pub struct EventTx(UnboundedSender<AppEvent>);

impl EventTx {
    pub fn send(&self, event: AppEvent) {
        let _ = self.0.send(event);
    }

    /// Run blocking work off the loop and send what it comes to as one event.
    /// `None` means the work panicked. The event is sent even then: a fold
    /// that waits for it holds a guard.
    pub fn send_from_blocking<T: Send + 'static>(
        &self,
        work: impl FnOnce() -> T + Send + 'static,
        event: impl FnOnce(Option<T>) -> AppEvent + Send + 'static,
    ) {
        let tx = self.clone();
        tokio::spawn(async move {
            let done = tokio::task::spawn_blocking(work).await.ok();
            tx.send(event(done));
        });
    }

    pub fn notify(&self, text: impl Into<String>, severity: Severity) {
        self.send(AppEvent::Notify(text.into(), severity));
    }

    pub fn info(&self, text: impl Into<String>) {
        self.notify(text, Severity::Information);
    }

    pub fn error(&self, text: impl Into<String>) {
        self.notify(text, Severity::Error);
    }
}

/// A bare channel for tests: no stdin-polling reader thread, no tick task.
/// [`start`] spawns both, and every test fixture that called it added another
/// detached thread competing for the test binary's stdin.
#[cfg(test)]
pub fn test_channel() -> (EventTx, UnboundedReceiver<AppEvent>) {
    let (tx, rx) = unbounded_channel::<AppEvent>();
    (EventTx(tx), rx)
}

/// Create the channel and start the input reader and tick timer.
pub fn start() -> (EventTx, UnboundedReceiver<AppEvent>) {
    let (tx, rx) = unbounded_channel::<AppEvent>();

    // Terminal input: crossterm's read() blocks, so it gets its own OS thread.
    let input_tx = tx.clone();
    std::thread::spawn(move || {
        loop {
            match event::poll(Duration::from_millis(200)) {
                Ok(true) => match event::read() {
                    Ok(ev) => {
                        if input_tx.send(AppEvent::Term(ev)).is_err() {
                            break;
                        }
                    }
                    Err(_) => break,
                },
                Ok(false) => {}
                Err(_) => break,
            }
        }
    });

    // Tick: drives spinners and notification expiry, every 100ms. The agent
    // engine gets its own tick twice as often: its fastest spinner turns
    // every 100ms, and a clock sampled no faster than the frames it shows
    // skips or repeats one whenever the two drift. Everything else keeps its
    // 100ms beat.
    let tick_tx = tx.clone();
    tokio::spawn(async move {
        let mut interval = tokio::time::interval(Duration::from_millis(50));
        let mut beat = false;
        loop {
            interval.tick().await;
            if tick_tx.send(AppEvent::Agents(AgentEvent::Tick)).is_err() {
                break;
            }
            beat = !beat;
            if beat && tick_tx.send(AppEvent::Tick).is_err() {
                break;
            }
        }
    });

    (EventTx(tx), rx)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn events_reach_the_receiver() {
        let (tx, mut rx) = start();
        tx.info("hello");
        let received = tokio::time::timeout(Duration::from_secs(2), rx.recv())
            .await
            .expect("timed out")
            .expect("channel closed");
        // A tick may arrive first; drain until the notification shows up.
        let mut event = received;
        for _ in 0..50 {
            if let AppEvent::Notify(text, severity) = &event {
                assert_eq!(text, "hello");
                assert_eq!(*severity, Severity::Information);
                return;
            }
            event = rx.recv().await.expect("channel closed");
        }
        panic!("notification never arrived");
    }
}
