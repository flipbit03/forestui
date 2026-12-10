//! Folder changes arrive as filesystem events, not timers (issue #74 D19–D21).
//!
//! One debounced `notify` watcher (inotify on Linux, FSEvents on macOS) runs on
//! its own thread and only *reports*: it sends the changed paths into the
//! event channel, and the main loop's fold works out what to refresh. Every
//! watch is non-recursive. What is watched:
//!
//! - the heartbeat directory (agent status, live sessions);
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
}

/// Triggers this close together share one reconcile.
const RECONCILE_GAP: Duration = Duration::from_secs(2);

/// What a set of watches stands for, in the resolved spelling the watcher
/// reports paths in. Built from app state; [`classify`] is pure over it.
#[derive(Debug, Default, Clone)]
pub struct Targets {
    pub live_dir: Option<PathBuf>,
    pub projects_dir: Option<PathBuf>,
    /// The selected pane's session folders (inside the projects dir).
    pub session_dirs: Vec<PathBuf>,
    /// Folder names a new project folder must match to belong to the
    /// selected pane: its own name, and for a workspace the `<slug>-` prefix.
    pub session_names: Option<(String, Option<String>)>,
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

    if let Some(projects) = &targets.projects_dir {
        if parent == Some(projects.as_path()) {
            // A project folder came or went: it may be the selected pane's.
            if let (Some(name), Some((own, prefix))) = (
                path.file_name().and_then(|n| n.to_str()),
                &targets.session_names,
            ) && (name == own
                || prefix
                    .as_ref()
                    .is_some_and(|p| name.starts_with(p.as_str())))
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
        let hit =
            // The main checkout switched branch.
            (parent == Some(common.as_path()) && is_head)
            // `worktrees/` itself appeared or went.
            || path == worktrees
            // A worktree's admin folder was created or removed.
            || parent == Some(worktrees.as_path())
            // A worktree switched branch (git writes HEAD via HEAD.lock and a
            // rename, so any event naming HEAD counts).
            || (is_head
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

/// A path's spelling resolved through its parent, for a folder that may not
/// exist right now (a hidden workspace): the parent's watch reports it so.
fn real_via_parent(path: &Path) -> PathBuf {
    match (path.parent(), path.file_name()) {
        (Some(parent), Some(name)) => real(parent).join(name),
        _ => path.to_path_buf(),
    }
}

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
            Raw::Lost(reason) => lost = Some(reason.or(lost.take().flatten())),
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
    /// Start watching. Unit tests never do, like they never connect to tmux.
    pub(super) fn watch_start(&mut self) {
        if self.watch.started || cfg!(test) {
            return;
        }
        self.watch.started = true;
        match start_watcher(self.tx.clone()) {
            Ok(watcher) => self.watch.watcher = Some(watcher),
            Err(error) => self.watch_failed(error),
        }
        // Neither the heartbeat directory nor Claude's projects directory
        // need exist yet — before the first Claude session they usually do
        // not — and a folder that does not exist cannot be watched, so the
        // first session would go unnoticed until a reconcile. Both are
        // created empty, which is what the plugin and Claude would do anyway.
        let _ = std::fs::create_dir_all(crate::services::live::live_dir());
        let _ = std::fs::create_dir_all(crate::services::claude_session::claude_projects_dir());
        self.resolve_git_common_dirs();
        self.watch_sync();
    }

    /// The one notice per run that live folder updates are not available.
    pub(super) fn watch_failed(&mut self, reason: String) {
        if std::mem::replace(&mut self.watch.failure_reported, true) {
            return;
        }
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
            if self.watch.git_common.contains_key(&repo.id) {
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

    /// What the current state asks to be watched.
    pub(super) fn watch_targets(&self) -> Targets {
        let mut targets = Targets {
            live_dir: Some(real(&crate::services::live::live_dir())),
            projects_dir: Some(real(&crate::services::claude_session::claude_projects_dir())),
            ..Targets::default()
        };
        if let Some(path) = self.state.selected_path() {
            let under = self.is_workspace_path(&path);
            targets.session_dirs = crate::services::claude_session::session_dirs(&path, under);
            targets.session_names = Some(crate::services::claude_session::session_folder_names(
                &path, under,
            ));
        }
        for repo in self.state.repositories() {
            if let Some(common) = self.watch.git_common.get(&repo.id) {
                targets.repos.push((repo.id, real(common)));
            }
        }
        for workspace in self.state.workspaces() {
            let folder = crate::util::expanduser(&workspace.path);
            targets
                .workspaces
                .push((workspace.id, real_via_parent(&folder)));
        }
        targets
    }

    /// Bring the set of watches in line with what the state asks for: add the
    /// new ones, drop the ones nothing needs any more. Re-adding a folder that
    /// was deleted and recreated is what makes its watch live again, so the
    /// reconcile drops everything first.
    pub(super) fn watch_sync(&mut self) {
        if self.watch.watcher.is_none() {
            return;
        }
        let targets = self.watch_targets();
        self.watch.targets = Some(targets.clone());
        let mut wanted: HashSet<PathBuf> = HashSet::new();
        wanted.extend(targets.live_dir.clone());
        wanted.extend(targets.projects_dir.clone());
        wanted.extend(targets.session_dirs.iter().cloned());
        for (_, common) in &targets.repos {
            wanted.insert(common.clone());
            let worktrees = common.join("worktrees");
            if worktrees.is_dir() {
                if let Ok(entries) = std::fs::read_dir(&worktrees) {
                    wanted.extend(entries.flatten().map(|e| e.path()).filter(|p| p.is_dir()));
                }
                wanted.insert(worktrees);
            }
        }
        for (_, folder) in &targets.workspaces {
            if let Some(parent) = folder.parent() {
                wanted.insert(parent.to_path_buf());
            }
            if folder.is_dir() {
                if let Ok(entries) = std::fs::read_dir(folder) {
                    wanted.extend(entries.flatten().map(|e| e.path()).filter(|p| p.is_dir()));
                }
                wanted.insert(folder.clone());
            }
        }
        // Only folders that exist can be watched; a missing one is covered by
        // its parent's watch or the reconcile.
        wanted.retain(|p| p.is_dir());

        let Some(watcher) = self.watch.watcher.as_mut() else {
            return;
        };
        let stale: Vec<PathBuf> = self.watch.watched.difference(&wanted).cloned().collect();
        for path in stale {
            let _ = watcher.unwatch(&path);
            self.watch.watched.remove(&path);
        }
        let mut failure = None;
        for path in wanted {
            if self.watch.watched.contains(&path) {
                continue;
            }
            match watcher.watch(&path, RecursiveMode::NonRecursive) {
                Ok(()) => {
                    self.watch.watched.insert(path);
                }
                Err(error) => failure = Some(format!("{} ({error})", path.display())),
            }
        }
        if let Some(reason) = failure {
            self.watch_failed(reason);
        }
    }

    /// Drop every watch and register them again — a folder deleted and
    /// recreated keeps a dead watch until it is re-added.
    fn watch_resync(&mut self) {
        if let Some(watcher) = self.watch.watcher.as_mut() {
            for path in self.watch.watched.drain() {
                let _ = watcher.unwatch(&path);
            }
        }
        self.watch_sync();
    }

    /// Fold a batch of changed paths into refreshes.
    pub(super) fn fold_fs(&mut self, paths: Vec<PathBuf>) {
        let targets = match &self.watch.targets {
            Some(targets) => targets.clone(),
            None => self.watch_targets(),
        };
        let mut refreshes: Vec<Refresh> = Vec::new();
        let add = |refresh: Refresh, refreshes: &mut Vec<Refresh>| {
            if !refreshes.contains(&refresh) {
                refreshes.push(refresh);
            }
        };
        for path in &paths {
            // An event naming a watched folder itself means it was removed,
            // renamed or recreated — and a watch follows the old inode, so it
            // is dead even if a folder of that name is back already. Forget
            // it, so the rewatch below adds it afresh.
            if self.watch.watched.remove(path) {
                if let Some(watcher) = self.watch.watcher.as_mut() {
                    let _ = watcher.unwatch(path);
                }
                add(Refresh::Rewatch, &mut refreshes);
            }
            for refresh in classify(path, &targets) {
                match refresh {
                    Refresh::WorkspaceEntry(id) => {
                        // A plain file written in the folder: nothing to do.
                        if !path.is_file() {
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
                Refresh::Sessions => {
                    if let Some(path) = self.state.selected_path() {
                        self.scan_sessions(&path);
                    }
                }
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
        // One switch back to forestui can arrive both as terminal focus and
        // as tmux showing its window again; a reconcile already run moments
        // ago has nothing new to find.
        if self
            .watch
            .last_reconcile
            .is_some_and(|at| at.elapsed() < RECONCILE_GAP)
        {
            return;
        }
        self.watch.last_reconcile = Some(std::time::Instant::now());
        self.refresh_visible_sessions();
        self.scan_live_sessions();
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
            projects_dir: Some("/h/.claude/projects".into()),
            session_dirs: vec![
                "/h/.claude/projects/-w-acme".into(),
                "/h/.claude/projects/-w-acme-api".into(),
            ],
            session_names: Some(("-w-acme".into(), Some("-w-acme-".into()))),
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

    #[test]
    fn heartbeats_drive_the_live_scan() {
        assert_eq!(
            c("/h/.config/forestui/live/abc.json"),
            vec![Refresh::LiveSessions]
        );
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
