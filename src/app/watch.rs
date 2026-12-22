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
use notify::{RecommendedWatcher, RecursiveMode, Watcher};
use std::collections::HashSet;
use std::path::{Path, PathBuf};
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
    pub git_common: std::collections::HashMap<Uuid, PathBuf>,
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
    inodes: std::collections::HashMap<PathBuf, u64>,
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

/// What a set of watches stands for, in the resolved spelling the watcher
/// reports paths in. Built from app state; [`classify`] is pure over it.
#[derive(Debug, Default, Clone)]
pub struct Targets {
    pub live_dir: Option<PathBuf>,
    /// Claude Code's own registry of running sessions (`<config>/sessions`).
    pub claude_sessions_dir: Option<PathBuf>,
    pub projects_dir: Option<PathBuf>,
    /// The selected pane's session folders (inside the projects dir).
    pub session_dirs: Vec<PathBuf>,
    /// Folder names a new project folder must match to belong to the
    /// selected pane: its own name, and for a workspace the `<slug>-` prefix.
    pub session_names: Option<(String, Option<String>)>,
    /// More folder names that belong to the selected pane: a workspace's
    /// repository worktrees' own (issue #74 R7).
    pub session_extra_names: Vec<String>,
    /// `(repository, git common dir)`.
    pub repos: Vec<(Uuid, PathBuf)>,
    /// `(workspace, folder)` for every tracked workspace, hidden included.
    pub workspaces: Vec<(Uuid, PathBuf)>,
}

/// What a changed path asks for.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub enum Refresh {
    LiveSessions,
    Sessions,
    Worktrees(Uuid),
    Workspace(Uuid),
    /// Something directly inside a workspace changed. Only a folder coming
    /// or going matters (it may be or become a repository); the fold checks
    /// which with one `stat`, so a log or history file written in the root
    /// of a workspace costs nothing more.
    WorkspaceEntry(Uuid),
    /// The set of folders to watch may have changed.
    Rewatch,
}

/// Map one changed path to what it asks to refresh. Works from paths alone —
/// never from event kinds, which FSEvents coalesces into flags.
pub fn classify(path: &Path, targets: &Targets) -> Vec<Refresh> {
    let mut out = Vec::new();
    let parent = path.parent();

    if let Some(live) = &targets.live_dir
        && (path == live || parent == Some(live.as_path()))
    {
        out.push(Refresh::LiveSessions);
    }

    // Claude rewrites its registry entry when a session starts, changes or
    // switches (`/clear`, `/resume`): a birth the plugin may not report.
    if let Some(sessions) = &targets.claude_sessions_dir
        && parent == Some(sessions.as_path())
        && path.extension().and_then(|e| e.to_str()) == Some("json")
        && !out.contains(&Refresh::LiveSessions)
    {
        out.push(Refresh::LiveSessions);
    }

    if let Some(projects) = &targets.projects_dir {
        if parent == Some(projects.as_path()) {
            // A project folder came or went: it may be the selected pane's.
            if let (Some(name), Some((own, prefix))) = (
                path.file_name().and_then(|n| n.to_str()),
                &targets.session_names,
            ) && (name == own
                || prefix
                    .as_ref()
                    .is_some_and(|p| name.starts_with(p.as_str()))
                || targets.session_extra_names.iter().any(|n| n == name))
            {
                out.push(Refresh::Sessions);
                out.push(Refresh::Rewatch);
            }
        } else if parent.is_some_and(|p| targets.session_dirs.iter().any(|d| d == p))
            && path.extension().and_then(|e| e.to_str()) == Some("jsonl")
        {
            out.push(Refresh::Sessions);
        }
    }

    for (repo, common) in &targets.repos {
        let worktrees = common.join("worktrees");
        let file_name = path.file_name().and_then(|n| n.to_str());
        let is_head = file_name == Some("HEAD");
        // Inside a worktree's admin folder, `gitdir` (rewritten by `git
        // worktree move`) and `locked` change what the listing says too.
        let is_admin_file = matches!(file_name, Some("HEAD" | "gitdir" | "locked"));
        let hit =
            // The main checkout switched branch.
            (parent == Some(common.as_path()) && is_head)
            // `worktrees/` itself appeared or went.
            || path == worktrees
            // A worktree's admin folder was created or removed.
            || parent == Some(worktrees.as_path())
            // A worktree switched branch (git writes HEAD via HEAD.lock and a
            // rename, so any event naming HEAD counts).
            || (is_admin_file
                && parent
                    .and_then(Path::parent)
                    .is_some_and(|grand| grand == worktrees));
        if hit {
            out.push(Refresh::Worktrees(*repo));
            if path == worktrees || parent == Some(worktrees.as_path()) {
                out.push(Refresh::Rewatch);
            }
        }
    }

    for (workspace, folder) in &targets.workspaces {
        // The folder itself (seen from its parent's watch, or its own).
        if path == folder {
            out.push(Refresh::Workspace(*workspace));
            out.push(Refresh::Rewatch);
        // A child appeared, went, or was renamed — or a file was written.
        } else if parent == Some(folder.as_path()) {
            out.push(Refresh::WorkspaceEntry(*workspace));
        // Inside a child: only its `.git` turning up or going matters.
        } else if path.file_name().and_then(|n| n.to_str()) == Some(".git")
            && parent.and_then(Path::parent) == Some(folder.as_path())
        {
            out.push(Refresh::Workspace(*workspace));
        }
    }

    out
}

/// The resolved spelling of a path, which is what the watcher reports.
fn real(path: &Path) -> PathBuf {
    std::fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf())
}

/// A folder's resolved spelling — through its parent when it does not exist
/// right now (a hidden workspace), which is how the parent's watch will
/// report it coming back.
fn real_via_parent(path: &Path) -> PathBuf {
    if let Ok(real) = std::fs::canonicalize(path) {
        return real;
    }
    match (path.parent(), path.file_name()) {
        (Some(parent), Some(name)) => real(parent).join(name),
        _ => path.to_path_buf(),
    }
}

/// What the state asks to be watched, as plain data: built on the main loop
/// without touching the filesystem, turned into a [`Plan`] off it.
#[derive(Debug, Clone, Default)]
pub struct WatchInputs {
    /// The selected pane's path, and whether it lists everything below it.
    pub selected: Option<(String, bool)>,
    /// Worktree folders outside the selected workspace whose sessions its
    /// list also shows (issue #74 R7).
    pub selected_worktrees: Vec<String>,
    pub repos: Vec<(Uuid, PathBuf)>,
    pub workspaces: Vec<(Uuid, PathBuf)>,
}

/// The targets events are classified against, and every folder to watch.
#[derive(Debug, Clone, Default)]
pub struct Plan {
    pub targets: Targets,
    pub wanted: HashSet<PathBuf>,
    /// Each wanted folder's inode, read with the plan (off the loop): an
    /// inotify watch follows the inode, so a folder whose inode changed (or
    /// that is gone) holds a dead watch, and one with the same inode does not.
    pub inodes: std::collections::HashMap<PathBuf, u64>,
}

/// A folder's inode, or `None` when it cannot be read.
fn inode(path: &Path) -> Option<u64> {
    use std::os::unix::fs::MetadataExt;
    std::fs::metadata(path).ok().map(|m| m.ino())
}

/// Resolve the inputs into targets and the folders to watch. Blocking — it
/// lists and resolves folders — so it runs on a blocking task.
pub fn plan(inputs: &WatchInputs) -> Plan {
    let mut targets = Targets {
        live_dir: Some(real(&crate::services::live::live_dir())),
        claude_sessions_dir: Some(real(&crate::services::live::claude_sessions_dir())),
        projects_dir: Some(real(&crate::services::claude_session::claude_projects_dir())),
        ..Targets::default()
    };
    if let Some((path, under)) = &inputs.selected {
        targets.session_dirs = crate::services::claude_session::session_dirs(path, *under);
        targets.session_names = Some(crate::services::claude_session::session_folder_names(
            path, *under,
        ));
    }
    for worktree in &inputs.selected_worktrees {
        targets
            .session_dirs
            .extend(crate::services::claude_session::session_dirs(
                worktree, false,
            ));
        targets
            .session_extra_names
            .push(crate::services::claude_session::session_folder_names(worktree, false).0);
    }
    targets.repos = inputs
        .repos
        .iter()
        .map(|(id, common)| (*id, real(common)))
        .collect();
    for (id, folder) in &inputs.workspaces {
        let resolved = real_via_parent(folder);
        // A workspace added through a symlink is also watched where the link
        // itself lives: removing or retargeting the link changes nothing in
        // the target's parent.
        let link = match (folder.parent(), folder.file_name()) {
            (Some(parent), Some(name)) => real(parent).join(name),
            _ => folder.clone(),
        };
        targets.workspaces.push((*id, resolved.clone()));
        if link != resolved {
            targets.workspaces.push((*id, link));
        }
    }

    let subfolders = |dir: &Path| -> Vec<PathBuf> {
        std::fs::read_dir(dir)
            .map(|entries| {
                entries
                    .flatten()
                    .map(|e| e.path())
                    .filter(|p| p.is_dir())
                    .collect()
            })
            .unwrap_or_default()
    };
    let mut wanted: HashSet<PathBuf> = HashSet::new();
    wanted.extend(targets.live_dir.clone());
    wanted.extend(targets.claude_sessions_dir.clone());
    wanted.extend(targets.projects_dir.clone());
    wanted.extend(targets.session_dirs.iter().cloned());
    for (_, common) in &targets.repos {
        wanted.insert(common.clone());
        let worktrees = common.join("worktrees");
        wanted.extend(subfolders(&worktrees));
        wanted.insert(worktrees);
    }
    for (_, folder) in &targets.workspaces {
        if let Some(parent) = folder.parent() {
            wanted.insert(parent.to_path_buf());
        }
        wanted.extend(subfolders(folder));
        wanted.insert(folder.clone());
    }
    // Only folders that exist can be watched; a missing one is covered by its
    // parent's watch or the reconcile.
    wanted.retain(|p| p.is_dir());
    let inodes = wanted
        .iter()
        .filter_map(|p| inode(p).map(|ino| (p.clone(), ino)))
        .collect();
    Plan {
        targets,
        wanted,
        inodes,
    }
}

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
            selected: self
                .state
                .selected_path()
                .map(|path| (path.clone(), self.is_workspace_path(&path))),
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
        let tx = self.tx.clone();
        tokio::spawn(async move {
            let planned = tokio::task::spawn_blocking(move || plan(&inputs)).await;
            if let Ok(planned) = planned {
                tx.send(AppEvent::WatchPlan(Box::new(planned), resync));
            } else {
                // Keep the ask: the fold owes the resync to the next plan.
                tx.send(AppEvent::WatchPlan(Box::default(), resync));
            }
        });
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

    fn targets() -> (Targets, Uuid, Uuid) {
        let repo = Uuid::new_v4();
        let ws = Uuid::new_v4();
        let t = Targets {
            live_dir: Some("/h/.config/forestui/live".into()),
            claude_sessions_dir: Some("/h/.claude/sessions".into()),
            projects_dir: Some("/h/.claude/projects".into()),
            session_dirs: vec![
                "/h/.claude/projects/-w-acme".into(),
                "/h/.claude/projects/-w-acme-api".into(),
            ],
            session_names: Some(("-w-acme".into(), Some("-w-acme-".into()))),
            session_extra_names: vec!["-f-acme-api-feat".into()],
            repos: vec![(repo, "/r/demo/.git".into())],
            workspaces: vec![(ws, "/w/acme".into())],
        };
        (t, repo, ws)
    }

    fn c(path: &str) -> Vec<Refresh> {
        classify(Path::new(path), &targets().0)
    }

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

    /// The plan watches a workspace, its parent and its subfolders, a
    /// repository's admin folders — and only folders that exist.
    #[test]
    fn the_plan_lists_every_folder_to_watch() {
        let dir = tempfile::tempdir().unwrap();
        let root = std::fs::canonicalize(dir.path()).unwrap();
        let ws = root.join("acme");
        std::fs::create_dir_all(ws.join("api")).unwrap();
        std::fs::write(ws.join("notes.txt"), "x").unwrap();
        let common = root.join("repo/.git");
        std::fs::create_dir_all(common.join("worktrees/feat")).unwrap();
        let (repo, w) = (Uuid::new_v4(), Uuid::new_v4());
        let planned = plan(&WatchInputs {
            selected: None,
            selected_worktrees: Vec::new(),
            repos: vec![(repo, common.clone())],
            workspaces: vec![(w, ws.clone()), (Uuid::new_v4(), root.join("gone"))],
        });
        for want in [
            &ws,
            &root,
            &ws.join("api"),
            &common,
            &common.join("worktrees"),
            &common.join("worktrees/feat"),
        ] {
            assert!(planned.wanted.contains(want), "{} missing", want.display());
        }
        assert!(!planned.wanted.contains(&ws.join("notes.txt")));
        assert!(
            !planned.wanted.contains(&root.join("gone")),
            "missing folders are not watched"
        );
        assert!(
            planned
                .targets
                .workspaces
                .iter()
                .any(|(_, f)| f == &root.join("gone")),
            "a hidden workspace is still a target, through its parent"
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

    /// A workspace added through a symlink is watched at the link too, and
    /// the plan records an inode for every folder it watches.
    #[test]
    fn a_symlinked_workspace_is_watched_at_the_link() {
        let dir = tempfile::tempdir().unwrap();
        let root = std::fs::canonicalize(dir.path()).unwrap();
        std::fs::create_dir_all(root.join("data/acme")).unwrap();
        std::fs::create_dir_all(root.join("ws")).unwrap();
        std::os::unix::fs::symlink(root.join("data/acme"), root.join("ws/acme")).unwrap();
        let id = Uuid::new_v4();
        let planned = plan(&WatchInputs {
            selected: None,
            selected_worktrees: Vec::new(),
            repos: Vec::new(),
            workspaces: vec![(id, root.join("ws/acme"))],
        });
        let folders: Vec<&PathBuf> = planned.targets.workspaces.iter().map(|(_, f)| f).collect();
        assert!(folders.contains(&&root.join("data/acme")), "the target");
        assert!(folders.contains(&&root.join("ws/acme")), "the link");
        assert!(
            planned.wanted.contains(&root.join("ws")),
            "the link's parent"
        );
        assert!(planned.inodes.contains_key(&root.join("ws")));
    }

    #[test]
    fn heartbeats_drive_the_live_scan() {
        assert_eq!(
            c("/h/.config/forestui/live/abc.json"),
            vec![Refresh::LiveSessions]
        );
    }

    /// Claude's own registry is a second source of births and session
    /// switches; its key files and anything deeper are not.
    #[test]
    fn claudes_registry_drives_the_live_scan() {
        assert_eq!(
            c("/h/.claude/sessions/58944.json"),
            vec![Refresh::LiveSessions]
        );
        assert!(c("/h/.claude/sessions/58944.abc.key").is_empty());
        assert!(c("/h/.claude/sessions/x/1.json").is_empty());
    }

    #[test]
    fn transcripts_of_the_selected_pane_rescan_sessions() {
        assert_eq!(
            c("/h/.claude/projects/-w-acme-api/s1.jsonl"),
            vec![Refresh::Sessions]
        );
        // Not a transcript, or another pane's folder: nothing.
        assert!(c("/h/.claude/projects/-w-acme-api/notes.txt").is_empty());
        assert!(c("/h/.claude/projects/-other/s1.jsonl").is_empty());
        // A new folder of the selected workspace joins the watch.
        assert_eq!(
            c("/h/.claude/projects/-w-acme-web"),
            vec![Refresh::Sessions, Refresh::Rewatch]
        );
        assert!(c("/h/.claude/projects/-elsewhere").is_empty());
        // So does the session folder of one of its repositories' worktrees
        // (issue #74 R7), which lives outside the workspace.
        assert_eq!(
            c("/h/.claude/projects/-f-acme-api-feat"),
            vec![Refresh::Sessions, Refresh::Rewatch]
        );
    }

    #[test]
    fn git_admin_changes_rescan_worktrees() {
        let (t, repo, _) = targets();
        let at = |p: &str| classify(Path::new(p), &t);
        assert_eq!(at("/r/demo/.git/HEAD"), vec![Refresh::Worktrees(repo)]);
        assert_eq!(
            at("/r/demo/.git/worktrees"),
            vec![Refresh::Worktrees(repo), Refresh::Rewatch]
        );
        assert_eq!(
            at("/r/demo/.git/worktrees/feat"),
            vec![Refresh::Worktrees(repo), Refresh::Rewatch]
        );
        assert_eq!(
            at("/r/demo/.git/worktrees/feat/HEAD"),
            vec![Refresh::Worktrees(repo)]
        );
        // `git worktree move` rewrites only `gitdir`; locking writes `locked`.
        for file in ["gitdir", "locked"] {
            assert_eq!(
                at(&format!("/r/demo/.git/worktrees/feat/{file}")),
                vec![Refresh::Worktrees(repo)],
                "{file}"
            );
        }
        // The noise git makes on every commit is ignored.
        for quiet in [
            "/r/demo/.git/index",
            "/r/demo/.git/index.lock",
            "/r/demo/.git/HEAD.lock",
            "/r/demo/.git/worktrees/feat/index",
            "/r/demo/.git/worktrees/feat/logs",
            "/r/demo/.git/logs",
        ] {
            assert!(at(quiet).is_empty(), "{quiet} should be ignored");
        }
    }

    #[test]
    fn workspace_folder_and_children() {
        let (t, _, ws) = targets();
        let at = |p: &str| classify(Path::new(p), &t);
        assert_eq!(
            at("/w/acme"),
            vec![Refresh::Workspace(ws), Refresh::Rewatch]
        );
        // Directly inside: the fold decides with a `stat` whether it matters.
        assert_eq!(at("/w/acme/infra"), vec![Refresh::WorkspaceEntry(ws)]);
        assert_eq!(at("/w/acme/infra/.git"), vec![Refresh::Workspace(ws)]);
        // Siblings in the parent ($HOME, say) are dropped before anything else.
        assert!(at("/w/.zsh_history").is_empty());
        assert!(at("/w/acme-other").is_empty());
        assert!(at("/w/acme/infra/src/main.rs").is_empty());
    }
}
