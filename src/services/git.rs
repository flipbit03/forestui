//! Git operations, executed by shelling out to the `git` binary.
//!
//! Shelling out keeps the argv identical to the Textual build, so behaviour
//! (including how `git` resolves config, hooks and credentials) is unchanged.

use chrono::{DateTime, TimeZone, Utc};
use std::fmt;
use std::path::{Path, PathBuf};
use tokio::process::Command;

#[derive(Debug, Clone)]
pub struct GitError(pub String);

impl fmt::Display for GitError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}", self.0)
    }
}

impl std::error::Error for GitError {}

pub type GitResult<T> = Result<T, GitError>;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WorktreeInfo {
    pub path: String,
    pub head: String,
    pub branch: Option<String>,
}

#[derive(Debug, Clone)]
pub struct CommitInfo {
    pub short_hash: String,
    pub timestamp: DateTime<Utc>,
}

/// A signal-killed process must not read as success; -1 fails every
/// `code != 0` check below.
fn exit_code(status: std::process::ExitStatus) -> i32 {
    crate::util::exit_code(status, -1)
}

/// Run a git command, returning `(exit_code, stdout, stderr)`.
///
/// Returns [`GitError`] when the process cannot be spawned at all — most
/// commonly a stale worktree whose directory has been deleted, which makes
/// `cwd` invalid.
async fn run_git(args: &[&str], cwd: Option<&Path>) -> GitResult<(i32, String, String)> {
    let mut cmd = Command::new("git");
    cmd.args(args);
    if let Some(dir) = cwd {
        cmd.current_dir(dir);
    }
    let output = cmd.output().await.map_err(|e| {
        GitError(format!(
            "Failed to run git in {}: {e}",
            cwd.map(|p| p.display().to_string()).unwrap_or_default()
        ))
    })?;
    Ok((
        exit_code(output.status),
        String::from_utf8_lossy(&output.stdout).trim().to_string(),
        String::from_utf8_lossy(&output.stderr).trim().to_string(),
    ))
}

fn expand(path: &str) -> PathBuf {
    crate::util::expanduser(path)
}

pub async fn get_current_branch(path: &str) -> GitResult<String> {
    let dir = expand(path);
    let (code, stdout, stderr) = run_git(&["branch", "--show-current"], Some(&dir)).await?;
    if code != 0 {
        return Err(GitError(format!("Failed to get current branch: {stderr}")));
    }
    Ok(if stdout.is_empty() {
        "HEAD".to_string()
    } else {
        stdout
    })
}

/// The repository's git common dir (`.git` for a normal checkout), absolute
/// — where git keeps `HEAD` and `worktrees/`, which forestui watches for
/// worktrees and branches changing. `None` when git cannot say.
pub async fn common_dir(path: &str) -> Option<std::path::PathBuf> {
    let dir = expand(path);
    let (code, stdout, _) = run_git(&["rev-parse", "--git-common-dir"], Some(&dir))
        .await
        .ok()?;
    if code != 0 || stdout.is_empty() {
        return None;
    }
    // Older gits print it relative to the working directory.
    let common = std::path::PathBuf::from(&stdout);
    let common = if common.is_absolute() {
        common
    } else {
        dir.join(common)
    };
    Some(std::fs::canonicalize(&common).unwrap_or(common))
}

pub async fn list_remotes(path: &str) -> GitResult<Vec<String>> {
    let dir = expand(path);
    let (code, stdout, stderr) = run_git(&["remote"], Some(&dir)).await?;
    if code != 0 {
        return Err(GitError(format!("Failed to list remotes: {stderr}")));
    }
    Ok(stdout
        .lines()
        .map(str::trim)
        .filter(|l| !l.is_empty())
        .map(str::to_string)
        .collect())
}

async fn safe_list_remotes(path: &str) -> Vec<String> {
    list_remotes(path).await.unwrap_or_default()
}

/// List branches. Remote branches keep their `<remote>/` prefix.
pub async fn list_branches(path: &str) -> GitResult<Vec<String>> {
    let dir = expand(path);
    // `git branch -a` returns remote refs and the bare remote names alongside
    // the local branches, and neither can be told apart without knowing what
    // the remotes are called.
    let remotes = safe_list_remotes(path).await;

    let (code, stdout, stderr) =
        run_git(&["branch", "-a", "--format=%(refname:short)"], Some(&dir)).await?;
    if code != 0 {
        return Err(GitError(format!("Failed to list branches: {stderr}")));
    }

    let mut branches = Vec::new();
    for raw in stdout.lines() {
        let line = raw.trim();
        if line.is_empty() || line.ends_with("/HEAD") {
            continue;
        }
        // Skip bare remote names (e.g. "origin" without a branch).
        if remotes.iter().any(|r| r == line) {
            continue;
        }
        branches.push(line.to_string());
    }
    branches.sort();
    Ok(branches)
}

/// Create a new worktree.
///
/// * `new_branch` — create `branch` fresh, optionally stemming from `base_branch`.
/// * otherwise — check out an existing branch, creating a local tracking branch
///   when the given branch is a remote one, to avoid a detached HEAD.
pub async fn create_worktree(
    repo_path: &str,
    worktree_path: &Path,
    branch: &str,
    new_branch: bool,
    base_branch: Option<&str>,
) -> GitResult<()> {
    let repo = expand(repo_path);
    if let Some(parent) = worktree_path.parent() {
        std::fs::create_dir_all(parent)
            .map_err(|e| GitError(format!("Failed to create worktree parent: {e}")))?;
    }
    let wt = worktree_path.to_string_lossy().to_string();
    let remotes = safe_list_remotes(repo_path).await;

    let (code, stderr) = if new_branch {
        let mut args = vec!["worktree", "add", "-b", branch, wt.as_str()];
        if let Some(base) = base_branch {
            args.push(base);
        }
        let (code, _out, stderr) = run_git(&args, Some(&repo)).await?;

        // A remote base can make git auto-set an upstream (branch.autoSetupMerge).
        // Unset it: new branches should be pushed with `git push -u origin <branch>`.
        if code == 0
            && let Some(base) = base_branch
            && remotes.iter().any(|r| base.starts_with(&format!("{r}/")))
        {
            let _ = run_git(&["branch", "--unset-upstream", branch], Some(worktree_path)).await;
        }
        (code, stderr)
    } else {
        let remote_prefix = remotes
            .iter()
            .find(|r| branch.starts_with(&format!("{r}/")))
            .map(|r| format!("{r}/"));

        if let Some(prefix) = remote_prefix {
            let local_branch = &branch[prefix.len()..];
            let (code, _out, stderr) = run_git(
                &[
                    "worktree",
                    "add",
                    "--track",
                    "-b",
                    local_branch,
                    wt.as_str(),
                    branch,
                ],
                Some(&repo),
            )
            .await?;
            (code, stderr)
        } else {
            let (code, _out, stderr) =
                run_git(&["worktree", "add", wt.as_str(), branch], Some(&repo)).await?;
            (code, stderr)
        }
    };

    if code != 0 {
        return Err(GitError(format!("Failed to create worktree: {stderr}")));
    }
    Ok(())
}

/// What a plain (non-forced) removal attempt decided.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RemoveOutcome {
    Removed,
    /// git refused because the tree holds uncommitted work. The summary is
    /// human-readable, e.g. "3 modified, 2 untracked".
    Dirty(String),
}

/// Remove a worktree without destroying uncommitted work.
///
/// `git worktree remove` refuses a tree with uncommitted changes or untracked
/// files. That refusal is a safety check, so it is surfaced as
/// [`RemoveOutcome::Dirty`] for the caller to confirm rather than papered over
/// with `--force`. `--force` runs only when there is provably nothing to lose:
/// the directory is already gone, or `git status` read the tree and found it
/// clean (a clean tree can still be refused, e.g. when it contains a
/// submodule). A tree whose status *cannot* be read is an error, not a force —
/// resolving that ambiguity in the destructive direction is the exact bug this
/// function exists to prevent. A locked worktree is also an error: git wants
/// `--force --force` for those, and offering "delete anyway" only to fail on
/// the lock would mislead.
pub async fn remove_worktree(repo_path: &str, worktree_path: &str) -> GitResult<RemoveOutcome> {
    let repo = expand(repo_path);
    let wt_dir = expand(worktree_path);
    let wt = wt_dir.to_string_lossy().to_string();

    let (code, _out, _err) = run_git(&["worktree", "remove", wt.as_str()], Some(&repo)).await?;
    if code == 0 {
        return Ok(RemoveOutcome::Removed);
    }

    if worktree_entry(&repo, &wt_dir).await == Some(WorktreeEntry::Locked) {
        return Err(GitError(
            "worktree is locked — unlock it first (git worktree unlock)".into(),
        ));
    }

    // Ask the tree itself instead of parsing stderr, whose wording is not a
    // stable interface across git versions.
    if wt_dir.exists() {
        match tree_state(&wt_dir).await {
            TreeState::Dirty(summary) => return Ok(RemoveOutcome::Dirty(summary)),
            TreeState::Clean => {}
            TreeState::Unreadable(reason) => {
                return Err(GitError(format!(
                    "cannot verify the worktree is clean: {reason}"
                )));
            }
        }
    }
    force_remove_worktree(repo_path, worktree_path).await?;
    Ok(RemoveOutcome::Removed)
}

/// Remove a worktree discarding whatever is in it. Only for after the user has
/// seen what they are about to lose (or there is provably nothing to lose).
pub async fn force_remove_worktree(repo_path: &str, worktree_path: &str) -> GitResult<()> {
    let repo = expand(repo_path);
    let wt_dir = expand(worktree_path);
    let wt = wt_dir.to_string_lossy().to_string();
    let (code, _out, stderr) =
        run_git(&["worktree", "remove", "--force", wt.as_str()], Some(&repo)).await?;
    if code == 0 {
        return Ok(());
    }
    // A pruned or gc'd entry fails even `--force` ("is not a working tree").
    // When git no longer knows the path and the directory is gone there is
    // nothing left to remove — failing here would strand the entry in the
    // sidebar with no way to ever delete it.
    if !wt_dir.exists() && worktree_entry(&repo, &wt_dir).await.is_none() {
        return Ok(());
    }
    Err(GitError(format!("Failed to remove worktree: {stderr}")))
}

/// What `git status` said about a tree that refused a plain removal.
enum TreeState {
    Clean,
    /// Summary like "3 modified, 2 untracked".
    Dirty(String),
    /// Status could not be read (dubious ownership, corrupt index, spawn
    /// failure) — the tree cannot be assumed clean.
    Unreadable(String),
}

async fn tree_state(dir: &Path) -> TreeState {
    // `--ignore-submodules=none`: without it a dirty submodule reads as clean,
    // and clean is the destructive direction here. git's own pre-removal
    // cleanliness check passes the same flag.
    let args = ["status", "--porcelain", "--ignore-submodules=none"];
    match run_git(&args, Some(dir)).await {
        Ok((0, stdout, _)) if stdout.is_empty() => TreeState::Clean,
        Ok((0, stdout, _)) => {
            let untracked = stdout.lines().filter(|l| l.starts_with("??")).count();
            let modified = stdout.lines().count() - untracked;
            let mut parts = Vec::new();
            if modified > 0 {
                parts.push(format!("{modified} modified"));
            }
            if untracked > 0 {
                parts.push(format!("{untracked} untracked"));
            }
            TreeState::Dirty(parts.join(", "))
        }
        Ok((_, _, stderr)) => TreeState::Unreadable(stderr),
        Err(error) => TreeState::Unreadable(error.to_string()),
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum WorktreeEntry {
    Listed,
    Locked,
}

/// Whether `git worktree list` knows the given directory, and whether it is
/// locked. `None` when git does not list it (or the list itself failed, which
/// callers must treat as "unknown", never as permission to force).
async fn worktree_entry(repo: &Path, wt_dir: &Path) -> Option<WorktreeEntry> {
    let (code, stdout, _err) = run_git(&["worktree", "list", "--porcelain"], Some(repo))
        .await
        .ok()?;
    if code != 0 {
        return None;
    }
    let target = std::fs::canonicalize(wt_dir).unwrap_or_else(|_| wt_dir.to_path_buf());
    for block in stdout.split("\n\n") {
        let mut path: Option<&str> = None;
        let mut locked = false;
        for line in block.lines() {
            let line = line.trim();
            if let Some(rest) = line.strip_prefix("worktree ") {
                path = Some(rest);
            } else if line == "locked" || line.starts_with("locked ") {
                locked = true;
            }
        }
        if let Some(p) = path {
            let p = Path::new(p);
            let p = std::fs::canonicalize(p).unwrap_or_else(|_| p.to_path_buf());
            if p == target {
                return Some(if locked {
                    WorktreeEntry::Locked
                } else {
                    WorktreeEntry::Listed
                });
            }
        }
    }
    None
}

pub async fn rename_branch(path: &str, old_name: &str, new_name: &str) -> GitResult<()> {
    let dir = expand(path);
    let (code, _out, stderr) = run_git(&["branch", "-m", old_name, new_name], Some(&dir)).await?;
    if code != 0 {
        return Err(GitError(format!("Failed to rename branch: {stderr}")));
    }
    Ok(())
}

/// Repair worktree references after the directory was moved.
pub async fn repair_worktree(repo_path: &str, worktree_path: &Path) -> GitResult<()> {
    let repo = expand(repo_path);
    let wt = worktree_path.to_string_lossy().to_string();
    let (code, _out, stderr) = run_git(&["worktree", "repair", wt.as_str()], Some(&repo)).await?;
    if code != 0 {
        return Err(GitError(format!("Failed to repair worktree: {stderr}")));
    }
    Ok(())
}

pub async fn list_worktrees(repo_path: &str) -> GitResult<Vec<WorktreeInfo>> {
    let repo = expand(repo_path);
    let (code, stdout, stderr) = run_git(&["worktree", "list", "--porcelain"], Some(&repo)).await?;
    if code != 0 {
        return Err(GitError(format!("Failed to list worktrees: {stderr}")));
    }
    Ok(parse_worktree_porcelain(&stdout))
}

/// Parse `git worktree list --porcelain` output.
///
/// A bare repository's own entry has no `HEAD` line — just `worktree <path>`
/// and `bare` — and must still be emitted: git puts the main entry first, and
/// a caller that skips the main checkout *by position* would otherwise skip a
/// real worktree in a bare-plus-worktrees layout instead.
pub fn parse_worktree_porcelain(stdout: &str) -> Vec<WorktreeInfo> {
    let mut worktrees = Vec::new();
    let mut current_path: Option<String> = None;
    let mut current_head: Option<String> = None;
    let mut current_branch: Option<String> = None;
    let mut current_bare = false;

    let flush = |worktrees: &mut Vec<WorktreeInfo>,
                 path: &mut Option<String>,
                 head: &mut Option<String>,
                 branch: &mut Option<String>,
                 bare: &mut bool| {
        if let Some(p) = path.take()
            && (head.is_some() || *bare)
        {
            worktrees.push(WorktreeInfo {
                path: p,
                head: head.clone().unwrap_or_default(),
                branch: branch.clone(),
            });
        }
        *path = None;
        *head = None;
        *branch = None;
        *bare = false;
    };

    for raw in stdout.split('\n') {
        let line = raw.trim();
        if let Some(rest) = line.strip_prefix("worktree ") {
            flush(
                &mut worktrees,
                &mut current_path,
                &mut current_head,
                &mut current_branch,
                &mut current_bare,
            );
            current_path = Some(rest.to_string());
        } else if let Some(rest) = line.strip_prefix("HEAD ") {
            current_head = Some(rest.to_string());
        } else if let Some(rest) = line.strip_prefix("branch ") {
            current_branch = Some(rest.replace("refs/heads/", ""));
        } else if line == "bare" {
            current_bare = true;
        } else if line.is_empty() {
            // Entries are blank-line separated; a blank with nothing pending
            // flushes nothing.
            flush(
                &mut worktrees,
                &mut current_path,
                &mut current_head,
                &mut current_branch,
                &mut current_bare,
            );
        }
    }
    flush(
        &mut worktrees,
        &mut current_path,
        &mut current_head,
        &mut current_branch,
        &mut current_bare,
    );
    worktrees
}

/// Short commit hash for a ref, or `None` when the ref cannot be resolved.
pub async fn get_ref(path: &str, reference: &str) -> Option<String> {
    let dir = expand(path);
    let (code, stdout, _err) = run_git(&["rev-parse", "--short", reference], Some(&dir))
        .await
        .ok()?;
    if code != 0 || stdout.trim().is_empty() {
        return None;
    }
    Some(stdout.trim().to_string())
}

pub async fn get_latest_commit(path: &str) -> GitResult<CommitInfo> {
    let dir = expand(path);
    let (code, stdout, stderr) = run_git(&["log", "-1", "--format=%H|%h|%ct"], Some(&dir)).await?;
    if code != 0 {
        return Err(GitError(format!("Failed to get latest commit: {stderr}")));
    }
    let parts: Vec<&str> = stdout.split('|').collect();
    if parts.len() != 3 {
        return Err(GitError("Unexpected git log output format".into()));
    }
    let secs: i64 = parts[2]
        .parse()
        .map_err(|_| GitError("Unexpected git log output format".into()))?;
    let timestamp = Utc
        .timestamp_opt(secs, 0)
        .single()
        .ok_or_else(|| GitError("Unexpected git log timestamp".into()))?;
    // parts[0] is the full hash; the UI only ever shows the short one.
    Ok(CommitInfo {
        short_hash: parts[1].to_string(),
        timestamp,
    })
}

pub async fn fetch(path: &str) -> GitResult<()> {
    let dir = expand(path);
    let (code, _out, stderr) = run_git(&["fetch"], Some(&dir)).await?;
    if code != 0 {
        return Err(GitError(format!("Failed to fetch: {stderr}")));
    }
    Ok(())
}

pub async fn pull(path: &str) -> GitResult<()> {
    let dir = expand(path);
    let (code, _out, stderr) = run_git(&["pull"], Some(&dir)).await?;
    if code != 0 {
        return Err(GitError(format!("Failed to pull: {stderr}")));
    }
    Ok(())
}

/// Whether the current branch has a remote tracking branch.
pub async fn has_remote_tracking(path: &str) -> GitResult<bool> {
    let dir = expand(path);
    let (code, stdout, _err) = run_git(
        &["rev-parse", "--abbrev-ref", "--symbolic-full-name", "@{u}"],
        Some(&dir),
    )
    .await?;
    Ok(code == 0 && !stdout.trim().is_empty())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A stale worktree (deleted directory) must surface as GitError, not a panic.
    #[tokio::test]
    async fn missing_cwd_raises_git_error() {
        assert!(
            get_latest_commit("/nonexistent/stale/worktree")
                .await
                .is_err()
        );
        assert!(
            has_remote_tracking("/nonexistent/stale/worktree")
                .await
                .is_err()
        );
        assert!(
            get_current_branch("/nonexistent/stale/worktree")
                .await
                .is_err()
        );
    }

    /// A shell that SIGKILLs itself is the cheapest real signal-killed status.
    fn killed_by_signal() -> std::process::ExitStatus {
        let status = std::process::Command::new("sh")
            .args(["-c", "kill -9 $$"])
            .status()
            .unwrap();
        assert!(status.code().is_none(), "expected a signal-killed process");
        status
    }

    /// A killed `git pull` must not report success.
    #[test]
    fn signal_killed_process_is_not_success() {
        assert_ne!(exit_code(killed_by_signal()), 0);
    }

    #[test]
    fn normal_exit_codes_pass_through() {
        let ok = std::process::Command::new("sh")
            .args(["-c", "exit 3"])
            .status()
            .unwrap();
        assert_eq!(exit_code(ok), 3);
    }

    #[test]
    fn porcelain_parsing() {
        let out = "worktree /repo\nHEAD abc123\nbranch refs/heads/main\n\
                   \nworktree /repo/wt\nHEAD def456\nbranch refs/heads/feat/x\n\
                   \nworktree /repo/detached\nHEAD 000111\ndetached\n";
        let parsed = parse_worktree_porcelain(out);
        assert_eq!(parsed.len(), 3);
        assert_eq!(parsed[0].path, "/repo");
        assert_eq!(parsed[0].branch.as_deref(), Some("main"));
        assert_eq!(parsed[1].branch.as_deref(), Some("feat/x"));
        assert_eq!(parsed[2].branch, None);
        assert_eq!(parsed[2].head, "000111");
    }

    /// A bare repository's entry has no HEAD line and must still come out
    /// first — consumers skip the main checkout by position, and dropping the
    /// bare entry would make them skip a real worktree instead.
    #[test]
    fn porcelain_parsing_keeps_the_bare_entry() {
        let out = "worktree /srv/repo.git\nbare\n\
                   \nworktree /srv/wt-one\nHEAD abc123\nbranch refs/heads/main\n";
        let parsed = parse_worktree_porcelain(out);
        assert_eq!(parsed.len(), 2);
        assert_eq!(parsed[0].path, "/srv/repo.git");
        assert_eq!(parsed[0].branch, None);
        assert_eq!(parsed[1].path, "/srv/wt-one");
        assert_eq!(parsed[1].branch.as_deref(), Some("main"));
    }

    #[tokio::test]
    async fn real_repo_roundtrip() {
        let dir = tempfile::tempdir().unwrap();
        let repo = dir.path().join("repo");
        std::fs::create_dir_all(&repo).unwrap();
        let repo_str = repo.to_string_lossy().to_string();

        for args in [
            vec!["init", "-b", "main"],
            vec!["config", "user.email", "t@example.com"],
            vec!["config", "user.name", "t"],
            vec!["commit", "--allow-empty", "-m", "init"],
        ] {
            let out = std::process::Command::new("git")
                .args(&args)
                .current_dir(&repo)
                .output()
                .unwrap();
            assert!(out.status.success(), "git {args:?} failed");
        }

        assert!(list_worktrees(&repo_str).await.is_ok());
        assert_eq!(get_current_branch(&repo_str).await.unwrap(), "main");
        assert!(
            list_branches(&repo_str)
                .await
                .unwrap()
                .contains(&"main".to_string())
        );
        assert!(get_latest_commit(&repo_str).await.is_ok());
        assert!(!has_remote_tracking(&repo_str).await.unwrap());
        assert!(list_remotes(&repo_str).await.unwrap().is_empty());

        let wt = dir.path().join("forest").join("wt1");
        create_worktree(&repo_str, &wt, "feat/x", true, None)
            .await
            .unwrap();
        assert!(wt.exists());
        assert!(
            list_branches(&repo_str)
                .await
                .unwrap()
                .contains(&"feat/x".to_string())
        );

        let listed = list_worktrees(&repo_str).await.unwrap();
        assert_eq!(listed.len(), 2);

        let outcome = remove_worktree(&repo_str, &wt.to_string_lossy())
            .await
            .unwrap();
        assert_eq!(outcome, RemoveOutcome::Removed);
        assert!(!wt.exists());
    }

    #[tokio::test]
    async fn a_dirty_worktree_is_refused_with_a_summary_not_destroyed() {
        let dir = tempfile::tempdir().unwrap();
        let repo = dir.path().join("repo");
        init_repo(&repo);
        let repo_str = repo.to_string_lossy().to_string();

        let wt = dir.path().join("wt-dirty");
        create_worktree(&repo_str, &wt, "feat/dirty", true, None)
            .await
            .unwrap();
        std::fs::write(wt.join("tracked.txt"), "committed").unwrap();
        git_in(&wt, &["add", "tracked.txt"]);
        git_in(&wt, &["commit", "-m", "add tracked"]);
        std::fs::write(wt.join("tracked.txt"), "edited but not committed").unwrap();
        std::fs::write(wt.join("scratch.txt"), "untracked").unwrap();

        let outcome = remove_worktree(&repo_str, &wt.to_string_lossy())
            .await
            .unwrap();
        assert_eq!(
            outcome,
            RemoveOutcome::Dirty("1 modified, 1 untracked".into())
        );
        // The refusal left the work in place.
        assert!(wt.join("scratch.txt").exists());

        force_remove_worktree(&repo_str, &wt.to_string_lossy())
            .await
            .unwrap();
        assert!(!wt.exists());
    }

    #[tokio::test]
    async fn a_locked_worktree_is_refused_with_an_unlock_hint() {
        let dir = tempfile::tempdir().unwrap();
        let repo = dir.path().join("repo");
        init_repo(&repo);
        let repo_str = repo.to_string_lossy().to_string();

        let wt = dir.path().join("wt-locked");
        create_worktree(&repo_str, &wt, "feat/locked", true, None)
            .await
            .unwrap();
        git_in(&repo, &["worktree", "lock", &wt.to_string_lossy()]);

        // Even a *dirty* locked tree must not reach the "Delete anyway"
        // prompt: git wants `--force --force` for locks, which the app never
        // passes, so confirming would fail with an unrelated lock error.
        std::fs::write(wt.join("scratch.txt"), "untracked").unwrap();
        let error = remove_worktree(&repo_str, &wt.to_string_lossy())
            .await
            .unwrap_err();
        assert!(error.to_string().contains("locked"), "got: {error}");
        assert!(wt.join("scratch.txt").exists());
    }

    #[tokio::test]
    async fn a_worktree_with_a_deleted_directory_is_removed_without_a_prompt() {
        let dir = tempfile::tempdir().unwrap();
        let repo = dir.path().join("repo");
        init_repo(&repo);
        let repo_str = repo.to_string_lossy().to_string();

        let wt = dir.path().join("wt-gone");
        create_worktree(&repo_str, &wt, "feat/gone", true, None)
            .await
            .unwrap();
        std::fs::remove_dir_all(&wt).unwrap();

        // A stale entry must not read as "dirty" — it force-removes silently.
        let outcome = remove_worktree(&repo_str, &wt.to_string_lossy())
            .await
            .unwrap();
        assert_eq!(outcome, RemoveOutcome::Removed);
        assert_eq!(list_worktrees(&repo_str).await.unwrap().len(), 1);
    }

    /// Run git in `dir`, panicking with the argv on failure. Tests only.
    fn git_in(dir: &Path, args: &[&str]) {
        let out = std::process::Command::new("git")
            .args(args)
            .current_dir(dir)
            .output()
            .unwrap();
        assert!(
            out.status.success(),
            "git {args:?} failed: {}",
            String::from_utf8_lossy(&out.stderr)
        );
    }

    fn init_repo(path: &Path) {
        std::fs::create_dir_all(path).unwrap();
        git_in(path, &["init", "-b", "main"]);
        git_in(path, &["config", "user.email", "t@example.com"]);
        git_in(path, &["config", "user.name", "t"]);
        git_in(path, &["commit", "--allow-empty", "-m", "init"]);
    }

    /// `git branch -a` returns more than branches: the bare remote names and
    /// `origin/HEAD` come back too, and neither is something to check out.
    #[tokio::test]
    async fn list_branches_keeps_remote_branches_but_not_remote_names() {
        let dir = tempfile::tempdir().unwrap();

        let upstream = dir.path().join("upstream");
        init_repo(&upstream);
        git_in(&upstream, &["branch", "feat/remote-only"]);

        let clone = dir.path().join("clone");
        init_repo(&clone);
        git_in(
            &clone,
            &["remote", "add", "origin", &upstream.to_string_lossy()],
        );
        git_in(&clone, &["fetch", "--no-tags", "origin"]);
        let clone_str = clone.to_string_lossy().to_string();

        let all = list_branches(&clone_str).await.unwrap();
        assert!(all.contains(&"main".to_string()));
        assert!(all.contains(&"origin/main".to_string()));
        assert!(all.contains(&"origin/feat/remote-only".to_string()));
        // The bare remote name is not a branch, and neither is its HEAD.
        assert!(!all.contains(&"origin".to_string()));
        assert!(!all.iter().any(|b| b.ends_with("/HEAD")));
    }
}
