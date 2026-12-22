//! Folder changes arrive as filesystem events, not timers (issue #74 D19–D21).
//!
//! One `notify` watcher (inotify on Linux, FSEvents on macOS) runs on its own
//! thread and only *reports*: a small batching thread gathers each burst for
//! 250ms and sends the changed paths into the event channel, and the main
//! loop's fold works out what to refresh. Every
//! watch is non-recursive. What is watched:
//!
//! - the heartbeat directory and Claude's own `sessions/` registry (agent
//!   status, live sessions — a Claude's *exit* is watched per process, in
//!   `services/pid_watch.rs`);
//! - the folder of `settings.json`, and of the file it links to: another
//!   forestui's save applies here at once;
//! - Claude's projects directory, and the selected pane's own session
//!   folders (a workspace's include every folder below it);
//! - each repository's git common dir, its `worktrees/` and each
//!   `worktrees/<name>/` (worktrees added or removed, branches switched);
//! - each workspace's folder, its parent (the folder vanishing or coming
//!   back) and its direct subfolders (a child becoming a repository).
//!
//! What a watch can miss — a parent folder deleted under a workspace, a mount
//! that changed underneath — the reconcile catches: startup, focus return
//! (terminal focus or tmux showing forestui's window again), and `r`. There
//! is deliberately no periodic re-check.

use super::App;
use crate::event::{AppEvent, EventTx, Severity};
use crate::services::watch_plan::{Plan, Refresh, Targets, WatchInputs, classify, inode, plan};
use notify::{RecommendedWatcher, RecursiveMode, Watcher};
use std::collections::{HashMap, HashSet};
use std::path::PathBuf;
use std::time::Duration;
use uuid::Uuid;

/// How long a burst of changes to one path is gathered before it is reported.
/// A working Claude appends to its transcript many times a second; this keeps
/// the session rescan to a few per second at most.
const DEBOUNCE: Duration = Duration::from_millis(250);

/// The watcher and what it currently watches.
#[derive(Default)]
pub struct WatchState {
    watcher: Option<RecommendedWatcher>,
    /// Paths with a watch in place, as they were registered.
    watched: HashSet<PathBuf>,
    /// Each repository's git common dir, once resolved.
    pub git_common: HashMap<Uuid, PathBuf>,
    /// Repositories whose git common dir is being looked up right now, so a
    /// second trigger (a listing landing first, a reconcile) spawns no
    /// duplicate `git rev-parse`.
    pub common_lookups: HashSet<Uuid>,
    /// The one notice per run (D21) has been shown.
    failure_reported: bool,
    /// Set once `start` ran, so it runs once.
    started: bool,
    /// What the current watches stand for, rebuilt only by `watch_sync`.
    /// Event batches classify against this rather than rebuilding it: that
    /// would list Claude's whole projects folder and resolve every watched
    /// path on the UI thread for every batch, several times a second while
    /// an agent writes its transcript.
    targets: Option<Targets>,
    /// When the last full reconcile ran, to merge near-simultaneous triggers.
    last_reconcile: Option<std::time::Instant>,
    /// The inode each watched folder had when its watch was added.
    inodes: HashMap<PathBuf, u64>,
    /// A plan is being worked out off the loop; another was asked for since
    /// (and whether either asked for a full resync).
    plan_in_flight: bool,
    plan_again: Option<bool>,
    /// The last transcript-driven session scan, and a trailing one owed.
    last_sessions_scan: Option<std::time::Instant>,
    pub(super) sessions_due: Option<std::time::Instant>,
    /// A resync asked of a plan that failed, owed to the next one.
    resync_owed: bool,
}

/// Triggers this close together share one reconcile.
const RECONCILE_GAP: Duration = Duration::from_secs(2);

/// Transcript-driven session rescans run at most this often: a working agent
/// appends to its transcript many times a second, and each rescan re-parses
/// that whole (possibly many-megabyte) file. The last change of a burst is
/// still picked up, this long after the previous scan at most.
const SESSIONS_GAP: Duration = Duration::from_secs(3);

/// What the watcher's callback hands the batching thread.
enum Raw {
    Paths(Vec<PathBuf>),
    /// The backend lost events (an overflowed inotify queue) or failed:
    /// nothing can say what changed, so everything is reconciled.
    Lost(Option<String>),
}

/// Start the watcher. Its callback only forwards raw events to a batching
/// thread, which gathers a burst for [`DEBOUNCE`] and sends it on as one
/// [`AppEvent::Fs`] — a working Claude appends to its transcript many times
/// a second, and one rescan per burst is all that needs.
fn start_watcher(tx: EventTx) -> Result<RecommendedWatcher, String> {
    let (raw_tx, raw_rx) = std::sync::mpsc::channel::<Raw>();
    let watcher = notify::recommended_watcher(move |event: notify::Result<notify::Event>| {
        let raw = match event {
            Ok(event) if event.need_rescan() => Raw::Lost(None),
            // inotify also reports *opening* and *reading* a watched folder
            // or file — including forestui's own scans (`git worktree list`
            // opens `.git/HEAD`, a live scan lists the heartbeat folder), so
            // forwarding them made every scan trigger the next. Only a close
            // after writing is a change.
            Ok(event) if is_access_only(&event.kind) => return,
            Ok(event) => Raw::Paths(event.paths),
            Err(error) => Raw::Lost(Some(error.to_string())),
        };
        let _ = raw_tx.send(raw);
    })
    .map_err(|e| e.to_string())?;
    std::thread::Builder::new()
        .name("forestui-watch".into())
        .spawn(move || batch(&raw_rx, &tx))
        .map_err(|e| e.to_string())?;
    Ok(watcher)
}

/// Whether an event only says something was opened or read — never a change.
fn is_access_only(kind: &notify::EventKind) -> bool {
    use notify::event::{AccessKind, AccessMode, EventKind};
    matches!(kind, EventKind::Access(access)
        if !matches!(access, AccessKind::Close(AccessMode::Write)))
}

/// The batching loop: block for the first event of a burst, gather the rest
/// for [`DEBOUNCE`], send the batch. Ends when the watcher (the sender) goes.
fn batch(raw_rx: &std::sync::mpsc::Receiver<Raw>, tx: &EventTx) {
    while let Ok(first) = raw_rx.recv() {
        let mut paths: Vec<PathBuf> = Vec::new();
        let mut lost: Option<Option<String>> = None;
        let mut take = |raw: Raw| match raw {
            Raw::Paths(more) => {
                for path in more {
                    if !paths.contains(&path) {
                        paths.push(path);
                    }
                }
            }
            // The first error of a burst is kept: it is the cause.
            Raw::Lost(reason) => lost = Some(lost.take().flatten().or(reason)),
        };
        take(first);
        let deadline = std::time::Instant::now() + DEBOUNCE;
        // Gathered until the window closes — or the watcher goes, in which
        // case what was gathered is still sent and the outer `recv` ends it.
        while let Some(left) = deadline.checked_duration_since(std::time::Instant::now()) {
            match raw_rx.recv_timeout(left) {
                Ok(raw) => take(raw),
                Err(_) => break,
            }
        }
        if let Some(reason) = lost {
            tx.send(AppEvent::FsLost(reason));
        }
        if !paths.is_empty() {
            tx.send(AppEvent::Fs(paths));
        }
    }
}

impl App {
    pub(super) fn fold_git_common_dir(&mut self, repo_id: Uuid, dir: Option<std::path::PathBuf>) {
        self.watch.common_lookups.remove(&repo_id);
        if let Some(dir) = dir {
            self.watch.git_common.insert(repo_id, dir);
            self.watch_sync();
        }
    }

    /// Start watching. Unit tests never do, like they never connect to tmux.
    pub(super) fn watch_start(&mut self) {
        if self.watch.started || cfg!(test) {
            return;
        }
        self.watch.started = true;
        // Startup is the first reconcile (`on_start` scans everything), so
        // the first tmux view showing forestui's window is not a "return".
        self.watch.last_reconcile = Some(std::time::Instant::now());
        match start_watcher(self.tx.clone()) {
            Ok(watcher) => self.watch.watcher = Some(watcher),
            Err(error) => self.watch_failed(error),
        }
        // Neither the heartbeat directory nor Claude's projects (or sessions)
        // directory need exist yet — before the first Claude session they usually do
        // not — and a folder that does not exist cannot be watched, so the
        // first session would go unnoticed until a reconcile. Both are
        // created empty, which is what the plugin and Claude would do anyway.
        let _ = std::fs::create_dir_all(crate::services::live::live_dir());
        let _ = std::fs::create_dir_all(crate::services::claude_session::claude_projects_dir());
        // Claude's own registry of running sessions too: a Claude started
        // before it existed would otherwise go unnoticed until a reconcile.
        let _ = std::fs::create_dir_all(crate::services::live::claude_sessions_dir());
        self.resolve_git_common_dirs();
        self.watch_sync();
    }

    /// The one notice per run that live folder updates are not available.
    pub(super) fn watch_failed(&mut self, reason: String) {
        if std::mem::replace(&mut self.watch.failure_reported, true) {
            return;
        }
        // The events that report this repaint only through what they change.
        self.redraw = true;
        self.notify(
            format!(
                "Live folder updates are unavailable: {reason}. forestui will refresh \
                 when you switch back to it."
            ),
            Severity::Warning,
        );
    }

    /// Resolve every repository's git common dir in the background.
    pub(super) fn resolve_git_common_dirs(&mut self) {
        if cfg!(test) {
            return;
        }
        for repo in self.state.repositories() {
            if self.watch.git_common.contains_key(&repo.id)
                || !self.watch.common_lookups.insert(repo.id)
            {
                continue;
            }
            let repo_id = repo.id;
            let source = repo.source_path.clone();
            let tx = self.tx.clone();
            tokio::spawn(async move {
                let dir = crate::services::git::common_dir(&source).await;
                tx.send(AppEvent::GitCommonDir { repo_id, dir });
            });
        }
    }

    /// What the current state asks to be watched, as plain data.
    pub(super) fn watch_inputs(&self) -> WatchInputs {
        WatchInputs {
            settings: self.settings_file.as_ref().map(|f| f.path().to_path_buf()),
            selected: self
                .state
                .selected_path()
                .map(|path| self.pane_scope(&path)),
            selected_worktrees: self
                .state
                .selection
                .workspace_id()
                .map(|id| self.workspace_worktree_paths(id))
                .unwrap_or_default(),
            repos: self
                .state
                .repositories()
                .iter()
                .filter_map(|repo| {
                    self.watch
                        .git_common
                        .get(&repo.id)
                        .map(|common| (repo.id, common.clone()))
                })
                .collect(),
            workspaces: self
                .state
                .workspaces()
                .iter()
                .map(|w| (w.id, crate::util::expanduser(&w.path)))
                .collect(),
        }
    }

    /// Bring the set of watches in line with what the state asks for. The
    /// folders are listed and resolved on a blocking task (they are on disk,
    /// and selection changes run this); the result comes back as
    /// [`AppEvent::WatchPlan`] and [`Self::fold_watch_plan`] applies it.
    pub(super) fn watch_sync(&mut self) {
        self.request_plan(false);
    }

    /// Drop every watch and register them again — a folder deleted and
    /// recreated keeps a dead watch until it is re-added.
    fn watch_resync(&mut self) {
        self.request_plan(true);
    }

    fn request_plan(&mut self, resync: bool) {
        if self.watch.watcher.is_none() {
            return;
        }
        if self.watch.plan_in_flight {
            let again = self.watch.plan_again.unwrap_or(false) || resync;
            self.watch.plan_again = Some(again);
            return;
        }
        self.watch.plan_in_flight = true;
        let inputs = self.watch_inputs();
        self.tx.send_from_blocking(
            move || plan(&inputs),
            // A failed plan still carries the ask: the fold owes the resync
            // to the next one.
            move |planned| AppEvent::WatchPlan(Box::new(planned.unwrap_or_default()), resync),
        );
    }

    /// Apply a plan: one batch of watch changes (on macOS each separate call
    /// would restart the FSEvents stream). A folder that vanished between
    /// the plan and the watch is not a failure — its parent's watch or the
    /// reconcile covers it.
    pub(super) fn fold_watch_plan(&mut self, plan: Plan, resync: bool) {
        self.watch.plan_in_flight = false;
        // An empty plan is a failed planning task: keep what is watched, and
        // owe a resync it was asked for to the next plan that works.
        let resync = resync || std::mem::take(&mut self.watch.resync_owed);
        if plan.targets.live_dir.is_none() {
            self.watch.resync_owed = resync;
        } else {
            // Inodes are taken only for watches this fold adds (below): an
            // already-watched folder keeps the inode its watch was made on,
            // or a delete-and-recreate read by this plan would hide the dead
            // watch from the check in `fold_fs`.
            let plan_inodes = plan.inodes;
            self.watch.targets = Some(plan.targets);
            if let Some(watcher) = self.watch.watcher.as_mut() {
                let remove: Vec<PathBuf> = if resync {
                    self.watch.watched.drain().collect()
                } else {
                    let stale: Vec<PathBuf> = self
                        .watch
                        .watched
                        .difference(&plan.wanted)
                        .cloned()
                        .collect();
                    for path in &stale {
                        self.watch.watched.remove(path);
                    }
                    stale
                };
                let mut paths = watcher.paths_mut();
                for path in &remove {
                    let _ = paths.remove(path);
                    self.watch.inodes.remove(path);
                }
                let mut added = Vec::new();
                let mut failure = None;
                for path in plan.wanted {
                    if self.watch.watched.contains(&path) {
                        continue;
                    }
                    match paths.add(&path, RecursiveMode::NonRecursive) {
                        Ok(()) => added.push(path),
                        // Only what disables live updates as a whole is worth
                        // the one notice: the watch limit, or the heartbeat or
                        // projects folder. A single folder that vanished or
                        // cannot be read (a root-owned subfolder of a
                        // workspace) is left to its parent's watch and the
                        // reconcile.
                        Err(error) => {
                            let essential = self.watch.targets.as_ref().is_some_and(|t| {
                                t.live_dir.as_ref() == Some(&path)
                                    || t.projects_dir.as_ref() == Some(&path)
                            });
                            if matches!(error.kind, notify::ErrorKind::MaxFilesWatch) || essential {
                                failure = Some(format!("{} ({error})", path.display()));
                            }
                        }
                    }
                }
                if let Err(error) = paths.commit() {
                    failure = Some(error.to_string());
                }
                for path in &added {
                    match plan_inodes.get(path) {
                        Some(&ino) => {
                            self.watch.inodes.insert(path.clone(), ino);
                        }
                        None => {
                            self.watch.inodes.remove(path);
                        }
                    }
                }
                self.watch.watched.extend(added);
                if let Some(reason) = failure {
                    self.watch_failed(reason);
                }
            }
        }
        if let Some(resync) = self.watch.plan_again.take() {
            self.request_plan(resync);
        }
    }

    /// A transcript changed: rescan the pane's sessions now, or — inside
    /// [`SESSIONS_GAP`] of the last one — once that gap is over.
    pub(super) fn transcript_changed(&mut self) {
        let now = std::time::Instant::now();
        match self.watch.last_sessions_scan {
            Some(last) if now.duration_since(last) < SESSIONS_GAP => {
                self.watch.sessions_due.get_or_insert(last + SESSIONS_GAP);
            }
            _ => {
                self.watch.last_sessions_scan = Some(now);
                if let Some(path) = self.state.selected_path() {
                    self.scan_sessions(&path);
                }
            }
        }
    }

    /// Called from the UI tick: run a trailing session scan that is owed.
    /// Not a check of anything on disk — only the deferred end of a burst.
    pub(super) fn watch_tick(&mut self) {
        if self
            .watch
            .sessions_due
            .is_some_and(|due| std::time::Instant::now() >= due)
        {
            self.watch.sessions_due = None;
            self.watch.last_sessions_scan = Some(std::time::Instant::now());
            if let Some(path) = self.state.selected_path() {
                self.scan_sessions(&path);
            }
        }
    }

    /// Fold a batch of changed paths into refreshes.
    pub(super) fn fold_fs(&mut self, paths: Vec<PathBuf>) {
        let targets = match &self.watch.targets {
            Some(targets) => targets.clone(),
            // Before the first plan lands (tests; never with live watches,
            // which only exist once a plan was applied).
            None => plan(&self.watch_inputs()).targets,
        };
        let mut refreshes: Vec<Refresh> = Vec::new();
        let add = |refresh: Refresh, refreshes: &mut Vec<Refresh>| {
            if !refreshes.contains(&refresh) {
                refreshes.push(refresh);
            }
        };
        for path in &paths {
            let was_watched = self.watch.watched.contains(path);
            // An event naming a watched folder itself may mean it was removed,
            // renamed or recreated — and a watch follows the old inode, so it
            // is then dead even if a folder of that name is back already.
            // Linux only: an inotify watch follows the inode, while FSEvents
            // watches by path and may name a folder for changes inside it. A
            // watched folder that is gone, or is back as a different folder
            // (another inode), holds a dead watch — one merely touched or
            // chmod-ed (same inode) does not, and keeps it.
            let dead = cfg!(target_os = "linux")
                && self.watch.watched.contains(path)
                && match inode(path) {
                    None => true,
                    Some(now) => self.watch.inodes.get(path).is_some_and(|&was| was != now),
                };
            if dead {
                self.watch.watched.remove(path);
                self.watch.inodes.remove(path);
                if let Some(watcher) = self.watch.watcher.as_mut() {
                    let _ = watcher.unwatch(path);
                }
                // Its subfolders' watches (non-recursive, so notify keeps
                // them) followed the old inode too: unwatch and forget them,
                // so none leaks and the rewatch adds what is there now.
                let below: Vec<PathBuf> = self
                    .watch
                    .watched
                    .iter()
                    .filter(|watched| watched.starts_with(path))
                    .cloned()
                    .collect();
                if let Some(watcher) = self.watch.watcher.as_mut() {
                    for child in &below {
                        let _ = watcher.unwatch(child);
                    }
                }
                for child in &below {
                    self.watch.watched.remove(child);
                    self.watch.inodes.remove(child);
                }
                add(Refresh::Rewatch, &mut refreshes);
            }
            for refresh in classify(path, &targets) {
                match refresh {
                    Refresh::WorkspaceEntry(id) => {
                        // Only a folder matters: one that is there, or one
                        // that went and was known to be a folder (watched, or
                        // a listed repository). A file — or a temp file
                        // already renamed away — costs nothing more.
                        let name = path.file_name().and_then(|n| n.to_str());
                        let known_folder = was_watched
                            || name.is_some_and(|name| {
                                self.workspace_children
                                    .get(&id)
                                    .is_some_and(|children| children.iter().any(|c| c == name))
                            });
                        if path.is_dir() || (!path.exists() && known_folder) {
                            add(Refresh::Workspace(id), &mut refreshes);
                            add(Refresh::Rewatch, &mut refreshes);
                        }
                    }
                    other => add(other, &mut refreshes),
                }
            }
        }
        for refresh in refreshes {
            match refresh {
                Refresh::LiveSessions => self.request_live_scan(),
                Refresh::Settings => self.reread_settings(),
                Refresh::Sessions => self.transcript_changed(),
                Refresh::Worktrees(repo) => self.scan_worktrees(repo),
                Refresh::Workspace(id) => self.scan_workspace(id),
                Refresh::WorkspaceEntry(_) => {}
                Refresh::Rewatch => self.watch_sync(),
            }
        }
    }

    /// The watcher lost events or failed: nothing can say what changed, so
    /// everything is reconciled — and a failure is said once.
    pub(super) fn fold_fs_lost(&mut self, reason: Option<String>) {
        if let Some(reason) = reason {
            self.watch_failed(reason);
        }
        self.reconcile_all();
    }

    /// The reconcile for a switch back to forestui. One switch can arrive
    /// both as terminal focus and as tmux showing its window again, so a
    /// return within [`RECONCILE_GAP`] of the last reconcile shares it. `r`
    /// and lost events always reconcile — they are not a duplicate of
    /// anything.
    pub(super) fn reconcile_on_return(&mut self) {
        if self
            .watch
            .last_reconcile
            .is_some_and(|at| at.elapsed() < RECONCILE_GAP)
        {
            return;
        }
        self.reconcile_all();
    }

    #[cfg(test)]
    pub(super) fn watch_resync_owed(&self) -> bool {
        self.watch.resync_owed
    }

    /// Whether heartbeats reach the app as events. When they cannot — the
    /// watcher would not start, or the heartbeat folder could not be watched
    /// — the agent engine falls back to its old per-tick `stat` of that one
    /// folder, because agent status is what a frozen view would cost most.
    pub(super) fn live_dir_watched(&self) -> bool {
        self.watch.watcher.is_some()
            && self
                .watch
                .targets
                .as_ref()
                .and_then(|t| t.live_dir.as_ref())
                .is_some_and(|live| self.watch.watched.contains(live))
    }

    /// The reconcile run at startup, on focus return and on `r`: everything a
    /// missed event could have left stale, and every watch re-registered.
    pub(super) fn reconcile_all(&mut self) {
        self.watch.last_reconcile = Some(std::time::Instant::now());
        self.reread_settings();
        // A session folder that came back (or went) since the list landed.
        self.note_missing_homes();
        self.refresh_visible_sessions();
        self.request_live_scan();
        self.scan_all_worktrees();
        self.scan_all_workspaces();
        self.resolve_git_common_dirs();
        self.watch_resync();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A burst becomes one batch with every path once; a lost-events report
    /// travels as its own event, keeping the first error.
    #[test]
    fn a_burst_is_one_batch() {
        let (raw_tx, raw_rx) = std::sync::mpsc::channel();
        let (tx, mut rx) = crate::event::test_channel();
        for path in ["/a", "/b", "/a"] {
            raw_tx.send(Raw::Paths(vec![path.into()])).unwrap();
        }
        raw_tx.send(Raw::Lost(Some("overflow".into()))).unwrap();
        raw_tx.send(Raw::Lost(None)).unwrap();
        raw_tx
            .send(Raw::Lost(Some("a later error".into())))
            .unwrap();
        drop(raw_tx);
        batch(&raw_rx, &tx);
        let mut got = Vec::new();
        while let Ok(event) = rx.try_recv() {
            got.push(format!("{event:?}"));
        }
        assert_eq!(
            got,
            [
                "FsLost(Some(\"overflow\"))".to_string(),
                "Fs([\"/a\", \"/b\"])".to_string()
            ]
        );
    }

    /// Opening or reading is not a change — forestui's own scans do both —
    /// but closing after a write is.
    #[test]
    fn reads_are_not_changes() {
        use notify::event::{AccessKind, AccessMode, CreateKind, EventKind};
        assert!(is_access_only(&EventKind::Access(AccessKind::Open(
            AccessMode::Any
        ))));
        assert!(is_access_only(&EventKind::Access(AccessKind::Read)));
        assert!(is_access_only(&EventKind::Access(AccessKind::Close(
            AccessMode::Read
        ))));
        assert!(!is_access_only(&EventKind::Access(AccessKind::Close(
            AccessMode::Write
        ))));
        assert!(!is_access_only(&EventKind::Create(CreateKind::Folder)));
    }
}
