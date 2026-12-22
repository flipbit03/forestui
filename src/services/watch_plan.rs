//! Which folders to watch, and what a change in one of them means.
//!
//! The planning lists and resolves folders, so it runs off the loop; the
//! classifying is pure over the plan. The watcher itself, and what the app does
//! with an event, are in `app/watch.rs`.

use super::claude_session::{self, SessionScope};
use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use uuid::Uuid;

/// What a set of watches stands for, in the resolved spelling the watcher
/// reports paths in. Built from app state; [`classify`] is pure over it.
#[derive(Debug, Default, Clone)]
pub struct Targets {
    pub live_dir: Option<PathBuf>,
    /// Claude Code's own registry of running sessions (`<config>/sessions`).
    pub claude_sessions_dir: Option<PathBuf>,
    pub projects_dir: Option<PathBuf>,
    /// The settings file, and each file on the way where it is a link.
    pub settings: Vec<PathBuf>,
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
    Settings,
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

    if targets.settings.iter().any(|file| path == file) {
        out.push(Refresh::Settings);
        // It may be a link now, or lead elsewhere.
        out.push(Refresh::Rewatch);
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
    pub settings: Option<PathBuf>,
    /// The sessions the selected pane lists.
    pub selected: Option<SessionScope>,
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
    pub inodes: HashMap<PathBuf, u64>,
}

/// A folder's inode, or `None` when it cannot be read.
pub fn inode(path: &Path) -> Option<u64> {
    use std::os::unix::fs::MetadataExt;
    std::fs::metadata(path).ok().map(|m| m.ino())
}

/// Resolve the inputs into targets and the folders to watch. Blocking — it
/// lists and resolves folders — so it runs on a blocking task.
pub fn plan(inputs: &WatchInputs) -> Plan {
    let mut targets = Targets {
        live_dir: Some(real(&super::live::live_dir())),
        claude_sessions_dir: Some(real(&super::live::claude_sessions_dir())),
        projects_dir: Some(real(&claude_session::claude_projects_dir())),
        ..Targets::default()
    };
    if let Some(file) = &inputs.settings {
        // Every link on the way: any of them can be made to lead elsewhere.
        targets.settings = crate::util::link_chain(file)
            .iter()
            .map(|at| match (at.parent(), at.file_name()) {
                (Some(folder), Some(name)) => real(folder).join(name),
                _ => at.clone(),
            })
            .collect();
    }
    if let Some(scope) = &inputs.selected {
        targets.session_dirs = claude_session::session_dirs(scope);
        targets.session_names = Some(claude_session::session_folder_names(scope));
    }
    for worktree in &inputs.selected_worktrees {
        let scope = SessionScope::Exact(worktree.clone());
        targets
            .session_dirs
            .extend(claude_session::session_dirs(&scope));
        targets
            .session_extra_names
            .push(claude_session::session_folder_names(&scope).0);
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
    let settings = targets.settings.iter().filter_map(|file| file.parent());
    wanted.extend(settings.map(Path::to_path_buf));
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
            settings: vec!["/h/.config/forestui/settings.json".into()],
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

    #[test]
    fn only_the_settings_file_itself_is_a_settings_change() {
        assert_eq!(
            c("/h/.config/forestui/settings.json"),
            [Refresh::Settings, Refresh::Rewatch]
        );
        // The half-written file beside it, the copies, and the rest of the folder.
        for other in [
            "settings.json.tmp-12",
            "settings.json.v0.bak",
            "latest_version_check.json",
        ] {
            assert_eq!(c(&format!("/h/.config/forestui/{other}")), []);
        }
    }

    /// A linked settings file is watched at every step: where the link is and
    /// where the data is, there already or not.
    #[test]
    fn a_linked_settings_file_is_watched_at_both_ends() {
        let dir = tempfile::tempdir().unwrap();
        let root = std::fs::canonicalize(dir.path()).unwrap();
        for folder in ["config", "dotfiles", "elsewhere"] {
            std::fs::create_dir(root.join(folder)).unwrap();
        }
        let (link, hop) = (root.join("config/s.json"), root.join("elsewhere/hop"));
        std::os::unix::fs::symlink("../elsewhere/hop", &link).unwrap();
        std::os::unix::fs::symlink(root.join("dotfiles/s.json"), &hop).unwrap();
        let planned = plan(&WatchInputs {
            settings: Some(link.clone()),
            ..WatchInputs::default()
        });
        for file in [link, hop, root.join("dotfiles/s.json")] {
            assert!(planned.wanted.contains(file.parent().unwrap()));
            let asks = classify(&file, &planned.targets);
            assert!(asks.contains(&Refresh::Settings), "{}", file.display());
        }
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
            settings: None,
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
            settings: None,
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
