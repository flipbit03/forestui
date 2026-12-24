//! Where each Claude session is running right now.
//!
//! **A running process is the only proof a session is live.** Files on disk
//! say which session a process runs, never whether it runs: a crash or a
//! `kill -9` skips every cleanup hook, and the files stay behind — of 34 in
//! one machine's `~/.claude/sessions/`, 33 named dead processes. So a scan
//! takes the process table first-hand and believes a record only while the
//! process it names is running, is Claude, and started when the record says
//! it did (a reused pid fails that last test).
//!
//! The records, merged per process:
//!
//! - **Heartbeats** — files the forestui plugin writes from inside every
//!   session (`~/.config/forestui/live/`), carrying the claude pid, its start
//!   time and the detailed agent state. Ours: stale ones are swept.
//! - **Claude's own registry** — `<claude config>/sessions/<pid>.json`, which
//!   Claude Code keeps for every interactive session, plugin or not. Read
//!   defensively (it is Claude's undocumented format, and never written or
//!   swept here); its `status` says whether the session is busy, waiting for
//!   the user, or free. How it and the heartbeat make one state is
//!   [`crate::services::live_state`].
//! - **Window stamps** (`@claude_session_id`) — the last resort, naming the
//!   session of a claude process found in a forestui window that neither
//!   record covers (no plugin, a Claude too old to keep a registry).
//!
//! When the two records name different sessions for one process — right
//! after `/clear` or `/resume`, before the plugin's hook has run — the one
//! written last wins.
//!
//! Where a session runs is read off the process tree, not off any record: a
//! claude whose ancestry reaches a pane of forestui's own tmux session is in
//! that window; anything else is elsewhere. Two processes on one session id
//! are both reported — that is a conversation about to fork.

use crate::agent_status::AgentState;
use crate::services::live_state::{self, Activity, Agent, Ask, ClaudeStatus, Details};
use crate::services::tmux;
use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};

/// Where a live session can be reached.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LivePlace {
    /// A window on forestui's own tmux session — somewhere to go.
    Window {
        window_id: String,
        window_name: String,
    },
    /// Running somewhere forestui will not take the user: another tmux
    /// session or server, or no tmux at all.
    Elsewhere { pid: u32 },
}

impl LivePlace {
    /// A key that tells one sighting of a session from another: the window
    /// it is in, or the process running it elsewhere.
    pub fn key(&self) -> String {
        match self {
            LivePlace::Window { window_id, .. } => window_id.clone(),
            LivePlace::Elsewhere { pid } => format!("pid:{pid}"),
        }
    }
}

/// One claude process running a session.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LiveCopy {
    pub pid: u32,
    pub place: LivePlace,
    /// The window's index as the status bar shows it (empty elsewhere).
    pub window_index: String,
    /// The tmux pane the process runs in (empty elsewhere).
    pub pane: String,
    /// Stopped by job control (Ctrl-Z): alive, and `fg` continues it.
    pub suspended: bool,
}

/// One live Claude session and where it is.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LiveSession {
    pub session_id: String,
    /// Where the primary copy runs: in a forestui window if any copy is.
    pub place: LivePlace,
    /// What the session is doing, by its last report and Claude's own record.
    pub activity: Activity,
    /// Which report that was. Bumped on every hook, so a repeated word is
    /// still news (see [`crate::agent_status::Tracker::observe`]).
    pub seq: u64,
    /// Where the session runs, for mapping it onto a worktree. Empty when no
    /// record says.
    pub cwd: String,
    /// The pane the primary copy runs in — the pane the screen check reads,
    /// rather than whichever pane happens to be active in the window. Empty
    /// elsewhere.
    pub pane: String,
    /// The primary copy's process.
    pub pid: u32,
    /// The primary copy's window index (empty elsewhere).
    pub window_index: String,
    /// The primary copy is stopped (Ctrl-Z).
    pub suspended: bool,
    /// Every *other* process running this same session id. Normally empty:
    /// two Claudes on one conversation diverge from one history.
    pub others: Vec<LiveCopy>,
}

impl LiveSession {
    /// A live session with no report from the plugin yet.
    #[cfg(test)]
    pub fn new(session_id: impl Into<String>, place: LivePlace) -> Self {
        let pid = match &place {
            LivePlace::Elsewhere { pid } => *pid,
            LivePlace::Window { .. } => 0,
        };
        Self {
            session_id: session_id.into(),
            place,
            activity: Activity::default(),
            seq: 0,
            cwd: String::new(),
            pane: String::new(),
            pid,
            window_index: String::new(),
            suspended: false,
            others: Vec::new(),
        }
    }

    /// Every process running this session, the primary first.
    pub fn copies(&self) -> impl Iterator<Item = LiveCopy> + '_ {
        std::iter::once(LiveCopy {
            pid: self.pid,
            place: self.place.clone(),
            window_index: self.window_index.clone(),
            pane: self.pane.clone(),
            suspended: self.suspended,
        })
        .chain(self.others.iter().cloned())
    }

    /// More than one process runs this session.
    pub fn duplicated(&self) -> bool {
        !self.others.is_empty()
    }
}

/// A session's heartbeat, as `heartbeat.sh` writes it from inside the session.
#[derive(Debug, Clone, PartialEq, Eq, serde::Deserialize)]
pub struct Heartbeat {
    pub session_id: String,
    pub pid: u32,
    #[serde(default)]
    pub tmux_pane: String,
    #[serde(default)]
    pub cwd: String,
    /// The plugin's word for what the session is doing; empty from a plugin
    /// too old to report it.
    #[serde(default)]
    pub status: String,
    #[serde(default)]
    pub seq: u64,
    /// When the claude process started, in [`start_key`]'s spelling; empty
    /// from a plugin too old to record it.
    #[serde(default)]
    pub proc_start: String,
    /// Agents running now; none from a plugin too old to report them.
    #[serde(default)]
    pub agents: Vec<Agent>,
    /// Commands left running in the background, as of the last turn's end.
    #[serde(default)]
    pub shells: usize,
    #[serde(default)]
    pub ask: Option<Ask>,
    #[serde(default)]
    pub error: String,
}

/// How old a heartbeat's `.tmp` sibling must be before a scan treats it as a
/// crashed write rather than one in progress.
const STALE_TMP: std::time::Duration = std::time::Duration::from_secs(60);

/// How far a process may have started after the moment a record says its
/// session started (both clocks are read with a second's resolution), before
/// the process is taken for a different one that reused the pid.
const START_SLACK_MS: u64 = 5_000;

/// Where the plugin writes heartbeats. Must match `heartbeat.sh` verbatim.
pub fn live_dir() -> PathBuf {
    crate::util::home_dir()
        .join(".config")
        .join("forestui")
        .join("live")
}

/// Where Claude Code keeps its registry of running sessions, one
/// `<pid>.json` per process.
pub fn claude_sessions_dir() -> PathBuf {
    crate::services::claude_plugin::claude_config_dir().join("sessions")
}

/// One process, as the scan needs it.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Proc {
    pub ppid: u32,
    /// Stopped by job control (`T` in `ps`'s state column).
    pub stopped: bool,
    pub comm: String,
    pub args: String,
    /// Seconds since the process started.
    pub age_secs: Option<u64>,
    /// The process's start time in [`start_key`]'s spelling — filled only for
    /// the processes a record names.
    pub start_key: Option<String>,
}

/// One pane of forestui's own tmux session.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Pane {
    pub pane_id: String,
    pub pane_pid: u32,
    pub window_id: String,
    pub window_index: String,
    pub window_name: String,
    /// The window's `@claude_session_id` stamp, if any.
    pub stamp: String,
}

/// Which file a record came from.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Source {
    Heartbeat,
    Claude,
}

/// One claim that a process runs a session.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Record {
    pub source: Source,
    pub pid: u32,
    pub session_id: String,
    /// When the record was last written, ms since the epoch: what decides
    /// between two records that disagree.
    pub written_ms: u64,
    /// The process start time the record was written for, in
    /// [`start_key`]'s spelling.
    pub start_key: Option<String>,
    /// When the record says its session started, ms since the epoch.
    pub started_ms: Option<u64>,
    pub state: AgentState,
    /// What a heartbeat says beyond its state (empty from Claude's record).
    pub details: Details,
    /// Claude's own status and since when (none from a heartbeat).
    pub status: Option<(ClaudeStatus, u64)>,
    pub seq: u64,
    pub cwd: String,
    /// The heartbeat file, for the sweep (none for Claude's own files).
    pub file: Option<PathBuf>,
}

/// The full liveness picture, or `None` when it could not be taken — `ps`
/// would not run. One `list-panes`, two folder reads and a handful of `ps`
/// runs: run off the UI loop like every other scan.
pub fn snapshot_checked() -> Option<Vec<LiveSession>> {
    // Before anything is read: the wait for a window being opened can take
    // seconds, and a process table from before it would miss what started.
    snapshot(&hold_window_scans())
}

fn snapshot(_held: &ScansHeld) -> Option<Vec<LiveSession>> {
    // Records before processes: a record read first names a process that
    // existed when the table was taken, so a session starting mid-scan is
    // not judged dead from a table taken before it. (A heartbeat rewritten
    // while the scan runs is protected by the sweep's own re-check.)
    let mut records = read_heartbeat_records(&live_dir());
    records.extend(read_claude_records(&claude_sessions_dir()));
    let mut procs = process_table()?;
    // `/proc` already gave every process its start time; `ps` did not.
    let named: Vec<u32> = records
        .iter()
        .map(|r| r.pid)
        .filter(|pid| procs.get(pid).is_some_and(|p| p.start_key.is_none()))
        .collect();
    for (pid, key) in start_keys(&named) {
        if let Some(proc) = procs.get_mut(&pid) {
            proc.start_key = Some(key);
        }
    }
    let panes = our_panes()?;
    let now = u64::try_from(crate::util::epoch_ms()).unwrap_or(u64::MAX);
    let resolved = resolve(&procs, &records, &panes, now);
    sweep(&records, &resolved.stale);
    Some(resolved.sessions)
}

/// Whether a session is running right now, asked first-hand — the resume
/// and delete guards' moment of truth. `None` when it could not be told.
pub fn session_place(session_id: &str) -> Option<Option<LiveSession>> {
    session_place_while_held(session_id, &hold_window_scans())
}

/// [`session_place`], for the one who holds the scans already.
pub fn session_place_while_held(session_id: &str, held: &ScansHeld) -> Option<Option<LiveSession>> {
    snapshot(held).map(|sessions| sessions.into_iter().find(|s| s.session_id == session_id))
}

/// What [`resolve`] decided.
#[derive(Debug, Default)]
pub struct Resolved {
    pub sessions: Vec<LiveSession>,
    /// Records whose process is gone, is not Claude, or is a different
    /// process on a reused pid.
    pub stale: Vec<usize>,
}

/// The pure core of [`snapshot_checked`]: which records hold, which process
/// runs which session, and where.
pub fn resolve(
    procs: &HashMap<u32, Proc>,
    records: &[Record],
    panes: &[Pane],
    now_ms: u64,
) -> Resolved {
    let mut stale = Vec::new();
    // pid → the records that hold for it.
    let mut by_pid: HashMap<u32, Vec<&Record>> = HashMap::new();
    for (index, record) in records.iter().enumerate() {
        match procs.get(&record.pid) {
            Some(proc)
                if looks_like_claude(&proc.comm, &proc.args)
                    && started_ok(record, proc, now_ms) =>
            {
                by_pid.entry(record.pid).or_default().push(record);
            }
            _ => stale.push(index),
        }
    }

    struct Claim {
        pid: u32,
        session_id: String,
        written_ms: u64,
        activity: Activity,
        seq: u64,
        cwd: String,
    }
    let mut claims: Vec<Claim> = Vec::new();
    for (pid, list) in &by_pid {
        // The newest record says which session the process runs now; a tie
        // goes to the heartbeat, which knows the state in detail.
        let Some(winner) = list
            .iter()
            .max_by_key(|r| (r.written_ms, r.source == Source::Heartbeat))
        else {
            continue;
        };
        let same: Vec<&&Record> = list
            .iter()
            .filter(|r| r.session_id == winner.session_id)
            .collect();
        let detailed = same
            .iter()
            .filter(|r| r.source == Source::Heartbeat)
            .max_by_key(|r| r.written_ms)
            .copied()
            .unwrap_or(winner);
        let activity = live_state::combine(
            live_state::Reported {
                state: detailed.state,
                at: detailed.written_ms,
                details: &detailed.details,
            },
            same.iter().find_map(|r| r.status),
        );
        let cwd = same
            .iter()
            .map(|r| r.cwd.as_str())
            .find(|cwd| !cwd.is_empty())
            .unwrap_or_default()
            .to_string();
        claims.push(Claim {
            pid: *pid,
            session_id: winner.session_id.clone(),
            written_ms: winner.written_ms,
            activity,
            seq: detailed.seq,
            cwd,
        });
    }

    // The last resort: a claude process in a stamped forestui window that no
    // record covers takes its session from the stamp. Strict about what
    // counts as Claude here — with no record behind it, a bare `node` in an
    // old Claude window must not pass.
    let mut children: HashMap<u32, Vec<u32>> = HashMap::new();
    for (pid, proc) in procs {
        children.entry(proc.ppid).or_default().push(*pid);
    }
    for pane in panes.iter().filter(|p| !p.stamp.is_empty()) {
        let mut queue = vec![(pane.pane_pid, 0u8)];
        while let Some((pid, depth)) = queue.pop() {
            // A claude a record already covers is settled — and nothing
            // below it is a session of its own.
            if by_pid.contains_key(&pid) {
                continue;
            }
            if let Some(proc) = procs.get(&pid)
                && looks_like_claude_strictly(&proc.comm, &proc.args)
            {
                if !claims.iter().any(|c| c.pid == pid) {
                    claims.push(Claim {
                        pid,
                        session_id: pane.stamp.clone(),
                        written_ms: 0,
                        activity: Activity::default(),
                        seq: 0,
                        cwd: String::new(),
                    });
                }
                continue;
            }
            if depth < 8
                && let Some(kids) = children.get(&pid)
            {
                queue.extend(kids.iter().map(|kid| (*kid, depth + 1)));
            }
        }
    }

    // Where each process runs: up its ancestry to a pane of ours.
    let pane_of: HashMap<u32, &Pane> = panes.iter().map(|p| (p.pane_pid, p)).collect();
    let locate = |pid: u32| -> LiveCopy {
        let mut at = pid;
        for _ in 0..64 {
            if let Some(pane) = pane_of.get(&at) {
                return LiveCopy {
                    pid,
                    place: LivePlace::Window {
                        window_id: pane.window_id.clone(),
                        window_name: pane.window_name.clone(),
                    },
                    window_index: pane.window_index.clone(),
                    pane: pane.pane_id.clone(),
                    suspended: false,
                };
            }
            match procs.get(&at) {
                Some(proc) if proc.ppid > 1 && proc.ppid != at => at = proc.ppid,
                _ => break,
            }
        }
        LiveCopy {
            pid,
            place: LivePlace::Elsewhere { pid },
            window_index: String::new(),
            pane: String::new(),
            suspended: false,
        }
    };

    let mut grouped: HashMap<String, Vec<(LiveCopy, Claim)>> = HashMap::new();
    for claim in claims {
        let mut copy = locate(claim.pid);
        copy.suspended = procs.get(&claim.pid).is_some_and(|p| p.stopped);
        grouped
            .entry(claim.session_id.clone())
            .or_default()
            .push((copy, claim));
    }

    let mut sessions: Vec<LiveSession> = grouped
        .into_iter()
        .filter_map(|(session_id, mut copies)| {
            // The primary copy: one in a forestui window, running, recently
            // reported — the one the card and the tab speak for.
            copies.sort_by_key(|(copy, claim)| {
                (
                    !matches!(copy.place, LivePlace::Window { .. }),
                    copy.suspended,
                    std::cmp::Reverse(claim.written_ms),
                    copy.pid,
                )
            });
            let mut copies = copies.into_iter();
            let (first, claim) = copies.next()?;
            Some(LiveSession {
                session_id,
                place: first.place,
                activity: claim.activity,
                seq: claim.seq,
                cwd: claim.cwd,
                pane: first.pane,
                pid: first.pid,
                window_index: first.window_index,
                suspended: first.suspended,
                others: copies.map(|(copy, _)| copy).collect(),
            })
        })
        .collect();
    sessions.sort_by(|a, b| a.session_id.cmp(&b.session_id));
    Resolved { sessions, stale }
}

/// Whether the process is the one the record was written for. A record that
/// carries the process's start time must match it exactly; one that only
/// says when its session started must not predate the process (a pid reused
/// later starts later); one that says neither is taken on its pid.
fn started_ok(record: &Record, proc: &Proc, now_ms: u64) -> bool {
    if let (Some(want), Some(have)) = (&record.start_key, &proc.start_key) {
        return want == have;
    }
    if let (Some(started), Some(age)) = (record.started_ms, proc.age_secs) {
        let process_started = now_ms.saturating_sub(age.saturating_mul(1000));
        return process_started <= started.saturating_add(START_SLACK_MS);
    }
    true
}

/// Delete the heartbeats that named a dead or different process. The
/// directory is ours; Claude's own registry is never touched. A file is
/// removed only if it is still the one that was judged: a Claude restarted
/// on the same session (the up arrow) rewrites it while the scan runs, and
/// that fresh report must not go with the stale one.
fn sweep(records: &[Record], stale: &[usize]) {
    for record in stale.iter().filter_map(|index| records.get(*index)) {
        let Some(file) = &record.file else {
            continue;
        };
        let unchanged = mtime_ms(file) == record.written_ms
            && std::fs::read_to_string(file)
                .ok()
                .and_then(|raw| serde_json::from_str::<Heartbeat>(&raw).ok())
                .is_some_and(|beat| beat.pid == record.pid);
        if unchanged {
            let _ = std::fs::remove_file(file);
        }
    }
}

/// A file's modification time, ms since the epoch.
fn mtime_ms(path: &Path) -> u64 {
    std::fs::metadata(path)
        .and_then(|m| m.modified())
        .ok()
        .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
        .map_or(0, |d| u64::try_from(d.as_millis()).unwrap_or(u64::MAX))
}

/// Every heartbeat file that parses, as records. Litter — a crashed write's
/// old temp file, an unparseable file, one whose name disagrees with its
/// content — is swept here; heartbeats naming a dead process are swept once
/// the scan has the process table (see [`sweep`]).
pub fn read_heartbeat_records(dir: &Path) -> Vec<Record> {
    read_heartbeat_files(dir)
        .into_iter()
        .map(|(path, beat)| Record {
            source: Source::Heartbeat,
            pid: beat.pid,
            written_ms: mtime_ms(&path),
            start_key: (!beat.proc_start.is_empty()).then(|| beat.proc_start.clone()),
            started_ms: None,
            state: AgentState::parse(&beat.status),
            details: Details {
                agents: beat.agents,
                commands: beat.shells,
                ask: beat.ask,
                error: beat.error,
            },
            status: None,
            seq: beat.seq,
            cwd: beat.cwd,
            session_id: beat.session_id,
            file: Some(path),
        })
        .collect()
}

/// The heartbeat files that parse, litter swept.
pub fn read_heartbeat_files(dir: &Path) -> Vec<(PathBuf, Heartbeat)> {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return Vec::new();
    };
    let mut beats = Vec::new();
    for entry in entries.flatten() {
        let path = entry.path();
        if path.extension().and_then(|e| e.to_str()) != Some("json") {
            // The plugin writes via a `.tmp` sibling and renames; a crash
            // between the two leaves the sibling forever. The directory is
            // wholly ours, so an old one is litter — but only an *old* one:
            // the hook's own write moves the directory's mtime, which starts
            // this very scan, and deleting its fresh sibling before the
            // rename would lose that report (a `Stop`, say) outright.
            let stale = entry
                .metadata()
                .and_then(|m| m.modified())
                .ok()
                .and_then(|modified| modified.elapsed().ok())
                .is_some_and(|age| age >= STALE_TMP);
            if path.extension().and_then(|e| e.to_str()) == Some("tmp") && stale {
                let _ = std::fs::remove_file(&path);
            }
            continue;
        }
        let Some(beat) = std::fs::read_to_string(&path)
            .ok()
            .and_then(|raw| serde_json::from_str::<Heartbeat>(&raw).ok())
        else {
            // Unparseable is stale by definition; the plugin writes atomically,
            // so this is a leftover of something else, not a half-write.
            let _ = std::fs::remove_file(&path);
            continue;
        };
        // The filename is the session id; a mismatch is a copied or tampered
        // file and is not trusted either way.
        if path.file_stem().and_then(|s| s.to_str()) != Some(beat.session_id.as_str()) {
            let _ = std::fs::remove_file(&path);
            continue;
        }
        beats.push((path, beat));
    }
    beats
}

/// Claude Code's own registry, as records. Every field is optional and the
/// shape is Claude's to change: a file that does not read as expected is
/// one record fewer, never an error, and nothing here is ever written.
pub fn read_claude_records(dir: &Path) -> Vec<Record> {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return Vec::new();
    };
    let mut records = Vec::new();
    for entry in entries.flatten() {
        let path = entry.path();
        if path.extension().and_then(|e| e.to_str()) != Some("json") {
            continue;
        }
        let Some(value) = std::fs::read_to_string(&path)
            .ok()
            .and_then(|raw| serde_json::from_str::<serde_json::Value>(&raw).ok())
        else {
            continue;
        };
        if let Some(record) = claude_record(&value, mtime_ms(&path)) {
            records.push(record);
        }
    }
    records
}

/// One entry of Claude's registry, read field by field.
fn claude_record(value: &serde_json::Value, mtime: u64) -> Option<Record> {
    let pid = u32::try_from(value.get("pid")?.as_u64()?).ok()?;
    let session_id = value.get("sessionId")?.as_str()?;
    if session_id.is_empty() {
        return None;
    }
    let number = |key: &str| value.get(key).and_then(serde_json::Value::as_u64);
    // `procStart` is the process's start in clock ticks since boot — the
    // same thing `/proc/<pid>/stat` holds, so it compares with
    // [`start_key`] on Linux only. Elsewhere `startedAt` stands in.
    let proc_start = if cfg!(target_os = "linux") {
        match value.get("procStart") {
            Some(serde_json::Value::String(s)) if !s.is_empty() => Some(s.clone()),
            Some(serde_json::Value::Number(n)) => Some(n.to_string()),
            _ => None,
        }
    } else {
        None
    };
    let updated = number("updatedAt").or_else(|| number("statusUpdatedAt"));
    let status = value
        .get("status")
        .and_then(serde_json::Value::as_str)
        .and_then(|word| {
            let waiting_for = value.get("waitingFor").and_then(|v| v.as_str());
            ClaudeStatus::parse(word, waiting_for.unwrap_or_default())
        })
        .map(|status| {
            let since = number("statusUpdatedAt").or(updated).unwrap_or(mtime);
            (status, since)
        });
    Some(Record {
        source: Source::Claude,
        pid,
        session_id: session_id.to_string(),
        // Claude rewrites the file when the session changes under the same
        // process (`/clear`, `/resume`), whether or not it bumps the time.
        written_ms: updated.unwrap_or(0).max(mtime),
        start_key: proc_start,
        started_ms: number("startedAt"),
        // The status says it all: see `live_state::combine`.
        state: AgentState::Idle,
        details: Details::default(),
        status,
        // Claude bumps the time on every status change: as good a counter
        // as the plugin's `seq` for telling news from a repeat.
        seq: number("statusUpdatedAt").or(updated).unwrap_or(0),
        cwd: value
            .get("cwd")
            .and_then(serde_json::Value::as_str)
            .unwrap_or_default()
            .to_string(),
        file: None,
    })
}

/// Every process on the machine: pid, parent, stopped or not, age, command.
/// On Linux it is read straight from `/proc` — no process to spawn, and no
/// `procps` needed on a slim host; elsewhere (or if `/proc` cannot be read)
/// from `ps`. `None` when neither answered: the scan then says it could not
/// tell, rather than read every session as stopped.
pub fn process_table() -> Option<HashMap<u32, Proc>> {
    #[cfg(target_os = "linux")]
    if let Some(table) = proc_table() {
        return Some(table);
    }
    ps_table()
}

/// The process table from `/proc`.
#[cfg(target_os = "linux")]
fn proc_table() -> Option<HashMap<u32, Proc>> {
    // SAFETY: `sysconf` takes no pointers and has no side effects.
    let ticks = u64::try_from(unsafe { libc::sysconf(libc::_SC_CLK_TCK) })
        .ok()
        .filter(|ticks| *ticks > 0)?;
    let boot = std::fs::read_to_string("/proc/stat")
        .ok()?
        .lines()
        .find_map(|line| line.strip_prefix("btime ")?.trim().parse::<u64>().ok())?;
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .ok()?
        .as_secs();
    let mut procs = HashMap::new();
    for entry in std::fs::read_dir("/proc").ok()?.flatten() {
        let Some(pid) = entry
            .file_name()
            .to_str()
            .and_then(|n| n.parse::<u32>().ok())
        else {
            continue;
        };
        // A process that exits while the folder is read is simply not there.
        let Some(mut proc) = std::fs::read_to_string(format!("/proc/{pid}/stat"))
            .ok()
            .and_then(|stat| parse_proc_stat(&stat, ticks, boot, now))
        else {
            continue;
        };
        proc.args = std::fs::read(format!("/proc/{pid}/cmdline"))
            .map(|raw| {
                raw.split(|byte| *byte == 0)
                    .filter(|arg| !arg.is_empty())
                    .map(|arg| String::from_utf8_lossy(arg).into_owned())
                    .collect::<Vec<_>>()
                    .join(" ")
            })
            .unwrap_or_default();
        procs.insert(pid, proc);
    }
    (!procs.is_empty()).then_some(procs)
}

/// One `/proc/<pid>/stat` line. The command name may hold spaces and
/// parentheses, so fields are counted from its *last* `)`: after it, the
/// state, the parent, and — twentieth — the start time in clock ticks since
/// boot. A zombie (`Z`) or a dead task (`X`) is no process at all.
#[cfg(any(target_os = "linux", test))]
pub fn parse_proc_stat(stat: &str, ticks: u64, boot: u64, now: u64) -> Option<Proc> {
    let open = stat.find('(')?;
    let close = stat.rfind(')')?;
    let comm = stat.get(open + 1..close)?.to_string();
    let fields: Vec<&str> = stat.get(close + 1..)?.split_whitespace().collect();
    let state = fields.first()?;
    if state.starts_with('Z') || state.starts_with('X') {
        return None;
    }
    let ppid = fields.get(1)?.parse().ok()?;
    let start: u64 = fields.get(19)?.parse().ok()?;
    let started = boot + start / ticks.max(1);
    Some(Proc {
        ppid,
        stopped: state.starts_with('T'),
        comm,
        args: String::new(),
        age_secs: Some(now.saturating_sub(started)),
        start_key: Some(start.to_string()),
    })
}

/// The process table from `ps`: three runs — `comm` and `args` each alone,
/// because macOS prints `comm` as a full path that may hold spaces, so one
/// line holding both could not be split reliably. All three or nothing.
fn ps_table() -> Option<HashMap<u32, Proc>> {
    let run = |fields: &str| -> Option<String> {
        let output = std::process::Command::new("ps")
            .args(["-A", "-o", fields])
            .output()
            .ok()?;
        output
            .status
            .success()
            .then(|| String::from_utf8_lossy(&output.stdout).into_owned())
    };
    let base = run("pid=,ppid=,stat=,etime=")?;
    let mut procs = parse_base(&base);
    if procs.is_empty() {
        return None;
    }
    // All three or nothing: a table without commands would read every
    // record as naming something other than Claude, and sweep them all.
    for (pid, comm) in parse_column(&run("pid=,comm=")?) {
        if let Some(proc) = procs.get_mut(&pid) {
            proc.comm = comm;
        }
    }
    for (pid, args) in parse_column(&run("pid=,args=")?) {
        if let Some(proc) = procs.get_mut(&pid) {
            proc.args = args;
        }
    }
    Some(procs)
}

/// `pid ppid stat etime` lines.
fn parse_base(out: &str) -> HashMap<u32, Proc> {
    out.lines()
        .filter_map(|line| {
            let mut words = line.split_whitespace();
            let pid = words.next()?.parse().ok()?;
            let ppid = words.next()?.parse().ok()?;
            let stat = words.next()?;
            // A zombie has exited — its parent just has not reaped it yet —
            // so it is no process at all here. Kept, it would read as live
            // and its (already readable) exit watch would fire forever.
            if stat.starts_with('Z') {
                return None;
            }
            let age_secs = words.next().and_then(parse_etime);
            Some((
                pid,
                Proc {
                    ppid,
                    stopped: stat.starts_with('T'),
                    age_secs,
                    ..Proc::default()
                },
            ))
        })
        .collect()
}

/// `pid rest-of-line` lines.
fn parse_column(out: &str) -> Vec<(u32, String)> {
    out.lines()
        .filter_map(|line| {
            let line = line.trim_start();
            let (pid, rest) = line.split_once(char::is_whitespace)?;
            Some((pid.parse().ok()?, rest.trim().to_string()))
        })
        .collect()
}

/// `ps`'s elapsed time, `[[dd-]hh:]mm:ss`, in seconds.
pub fn parse_etime(text: &str) -> Option<u64> {
    let (days, clock) = match text.split_once('-') {
        Some((days, clock)) => (days.parse::<u64>().ok()?, clock),
        None => (0, text),
    };
    let mut parts: Vec<u64> = clock
        .split(':')
        .map(|p| p.parse().ok())
        .collect::<Option<Vec<_>>>()?;
    if parts.is_empty() || parts.len() > 3 {
        return None;
    }
    while parts.len() < 3 {
        parts.insert(0, 0);
    }
    Some(days * 86_400 + parts[0] * 3_600 + parts[1] * 60 + parts[2])
}

/// Each process's start time, spelled the way `heartbeat.sh` records it:
/// the start field of `/proc/<pid>/stat` (clock ticks since boot) where
/// there is one, else `ps -o lstart=` in UTC and the C locale. Opaque: only
/// ever compared for equality.
pub fn start_keys(pids: &[u32]) -> HashMap<u32, String> {
    let mut keys = HashMap::new();
    let mut missing = Vec::new();
    for pid in pids.iter().copied().collect::<HashSet<_>>() {
        match std::fs::read_to_string(format!("/proc/{pid}/stat"))
            .ok()
            .and_then(|stat| proc_stat_start(&stat))
        {
            Some(key) => {
                keys.insert(pid, key);
            }
            None => missing.push(pid),
        }
    }
    if !missing.is_empty() && !Path::new("/proc/self/stat").exists() {
        let list = missing
            .iter()
            .map(u32::to_string)
            .collect::<Vec<_>>()
            .join(",");
        if let Ok(output) = std::process::Command::new("ps")
            .env("TZ", "UTC")
            .env("LC_ALL", "C")
            .args(["-o", "pid=,lstart=", "-p", &list])
            .output()
        {
            for (pid, lstart) in parse_column(&String::from_utf8_lossy(&output.stdout)) {
                keys.insert(pid, squeeze(&lstart));
            }
        }
    }
    keys
}

/// Runs of spaces to one, so `ps`'s column padding never decides equality.
pub fn squeeze(text: &str) -> String {
    text.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// The start time field of a `/proc/<pid>/stat` line. The command name may
/// hold spaces and parentheses, so fields are counted from its *last* `)`:
/// after it, the state is the first field and the start time the twentieth.
pub fn proc_stat_start(stat: &str) -> Option<String> {
    let (_, rest) = stat.rsplit_once(')')?;
    rest.split_whitespace().nth(19).map(str::to_string)
}

/// The panes of forestui's own tmux session, one `list-panes`. Empty outside
/// tmux: then nothing is in a window of ours. `None` when tmux should have
/// answered and did not (a reconnect in progress): a scan without the panes
/// would read every session as elsewhere.
fn our_panes() -> Option<Vec<Pane>> {
    if !tmux::is_inside_tmux() {
        return Some(Vec::new());
    }
    tmux::list_session_panes(
        "#{pane_id}\t#{pane_pid}\t#{window_id}\t#{window_index}\t#{@claude_session_id}\t#{window_name}",
    )
    .map(|out| parse_panes(&out))
}

pub type ScansHeld = std::sync::MutexGuard<'static, ()>;

/// Keep the scans from listing windows while the guard lives. Whoever opens a
/// window holds it until its tag is on the way to the main loop: a scan showing
/// the window first would have its tab drawn untagged for a moment.
pub fn hold_window_scans() -> ScansHeld {
    static WINDOWS: std::sync::Mutex<()> = std::sync::Mutex::new(());
    // It guards no data, so a panic elsewhere leaves nothing half done.
    WINDOWS.lock().unwrap_or_else(|e| e.into_inner())
}

/// Pure form of [`our_panes`]' parse. The window name goes last: it is the
/// one field that could hold a tab.
pub fn parse_panes(out: &str) -> Vec<Pane> {
    out.lines()
        .filter_map(|line| {
            let mut parts = line.splitn(6, '\t');
            let pane_id = parts.next()?.to_string();
            let pane_pid = parts.next()?.trim().parse().ok()?;
            let window_id = parts.next()?.to_string();
            let window_index = parts.next()?.to_string();
            let stamp = parts.next()?.to_string();
            // tmux prints a `$` in a name back as `\$`; the name is compared
            // with session titles and handed to the rename dialog.
            let window_name =
                crate::services::tmux_control::unescape_option(parts.next().unwrap_or_default());
            Some(Pane {
                pane_id,
                pane_pid,
                window_id,
                window_index,
                window_name,
                stamp,
            })
        })
        .collect()
}

/// Whether a process is Claude, from its `comm` and `args` as `ps` prints
/// them. Must agree with `heartbeat.sh`'s walk, which recorded the pid.
///
/// - `claude…` or `node…` as the executable (an npm install runs under node);
/// - a bare version as the executable — the native installer's binary is
///   `~/.local/share/claude/versions/2.1.337`, so that is what `comm` says;
/// - `claude …` as the command line, whatever the binary is called.
///
/// macOS prints `comm` as a full path and Linux as a bare name, so both are
/// compared by basename.
pub fn looks_like_claude(comm: &str, args: &str) -> bool {
    let comm = basename(comm.trim());
    comm.starts_with("node") || looks_like_claude_strictly(&comm, args)
}

/// [`looks_like_claude`] without the bare `node` allowance: for a process no
/// record vouches for, `node` must at least be running Claude's own code.
pub fn looks_like_claude_strictly(comm: &str, args: &str) -> bool {
    let comm = basename(comm.trim());
    let arg0 = basename(args.split_whitespace().next().unwrap_or(""));
    let is_version = {
        let parts: Vec<&str> = comm.split('.').collect();
        parts.len() >= 3
            && parts
                .iter()
                .all(|p| !p.is_empty() && p.chars().all(|c| c.is_ascii_digit()))
    };
    comm.starts_with("claude")
        || is_version
        || arg0.starts_with("claude")
        || (comm.starts_with("node") && args.contains("claude-code"))
}

fn basename(s: &str) -> String {
    s.rsplit('/').next().unwrap_or("").to_string()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn write_beat(dir: &Path, sid: &str, pid: u32, pane: &str) {
        std::fs::write(
            dir.join(format!("{sid}.json")),
            format!(
                "{{\"session_id\":\"{sid}\",\"pid\":{pid},\"tmux_pane\":\"{pane}\",\"cwd\":\"/x\"}}"
            ),
        )
        .unwrap();
    }

    /// A heartbeat is only as good as its process: dead or reused pids are
    /// swept off disk, not just skipped, so a crash cannot leave a session
    /// reading as live forever.
    #[test]
    fn stale_heartbeats_are_swept_and_live_ones_kept() {
        let dir = tempfile::tempdir().unwrap();
        write_beat(dir.path(), "alive-1", 100, "%5");
        write_beat(dir.path(), "dead-1", 200, "");
        std::fs::write(dir.path().join("garbage.json"), "not json").unwrap();
        // A crash between write and rename leaves the temp sibling behind;
        // an old one is litter. A fresh one is a hook mid-write — its rename
        // is coming, and deleting it would lose that report.
        let crashed = dir.path().join(".x.123.tmp");
        std::fs::write(&crashed, "half a beat").unwrap();
        std::fs::File::options()
            .write(true)
            .open(&crashed)
            .unwrap()
            .set_modified(std::time::SystemTime::now() - std::time::Duration::from_secs(120))
            .unwrap();
        std::fs::write(dir.path().join(".y.456.tmp"), "being written").unwrap();
        // A file whose name disagrees with its content is not trusted.
        std::fs::write(
            dir.path().join("mismatch.json"),
            "{\"session_id\":\"other\",\"pid\":100}",
        )
        .unwrap();

        let records = read_heartbeat_records(dir.path());
        assert_eq!(records.len(), 2, "litter is swept on read");
        // pid 100 is a running claude; 200 is gone.
        let procs = HashMap::from([(100u32, claude_proc(1))]);
        let resolved = resolve(&procs, &records, &[], 0);
        sweep(&records, &resolved.stale);
        assert_eq!(resolved.sessions.len(), 1);
        assert_eq!(resolved.sessions[0].session_id, "alive-1");
        assert_eq!(resolved.sessions[0].pid, 100);

        assert!(!dir.path().join("dead-1.json").exists(), "dead pid swept");
        assert!(!dir.path().join("garbage.json").exists(), "garbage swept");
        assert!(
            !dir.path().join(".x.123.tmp").exists(),
            "a crashed write's temp file swept"
        );
        assert!(
            dir.path().join(".y.456.tmp").exists(),
            "a write in progress is left alone"
        );
        assert!(
            !dir.path().join("mismatch.json").exists(),
            "mismatched file swept"
        );
        assert!(dir.path().join("alive-1.json").exists(), "live one kept");
    }

    /// The native installer's binary is named after its version; a heartbeat
    /// from such a session used to be swept as dead on the first scan.
    #[test]
    fn claude_is_recognised_however_it_was_installed() {
        assert!(looks_like_claude("2.1.337", "claude --model haiku"));
        assert!(looks_like_claude(
            "/Users/x/.local/share/claude/versions/2.1.337",
            "/Users/x/.local/bin/claude"
        ));
        assert!(looks_like_claude("claude", "claude"));
        assert!(looks_like_claude(
            "node",
            "node /usr/lib/node_modules/@anthropic-ai/claude-code/cli.js"
        ));
        assert!(
            looks_like_claude("2.1.337", ""),
            "version-named binary alone"
        );
        assert!(!looks_like_claude("zsh", "-zsh"));
        // With no record behind it, a bare node is not enough.
        assert!(!looks_like_claude_strictly("node", "node server.js"));
        assert!(looks_like_claude_strictly(
            "node",
            "node /usr/lib/node_modules/@anthropic-ai/claude-code/cli.js"
        ));
        assert!(looks_like_claude_strictly("2.1.337", ""));
        assert!(!looks_like_claude("python3", "python3 server.py"));
        assert!(
            !looks_like_claude("3.12", "python3.12"),
            "two-part versions are not claude"
        );
    }

    /// A missing directory is the common case (plugin not installed, nothing
    /// ever ran) and must be silence, not an error.
    fn running(beat: &Heartbeat) -> Vec<&str> {
        beat.agents.iter().map(|a| a.id.as_str()).collect()
    }

    /// The events a real session fired around two background subagents, one
    /// stopped by the user: that one never reports its end.
    #[cfg(unix)]
    #[test]
    fn the_script_tracks_running_agents() {
        let Some(script) = Script::new() else {
            return;
        };
        script.fire("UserPromptSubmit", "");
        let start = |id: &str, kind: &str| {
            script.fire(
                "SubagentStart",
                &format!(r#""agent_id":"{id}","agent_type":"{kind}""#),
            )
        };
        let one = start("a1", "Explore");
        assert_eq!(
            (one.status.as_str(), running(&one)),
            ("working", vec!["a1"])
        );
        let two = start("a2", "general-purpose");
        assert_eq!(running(&two), ["a1", "a2"]);
        assert_eq!(two.seq, one.seq, "an agent starting is not a new status");
        assert_eq!(running(&start("a2", "general-purpose")), ["a1", "a2"]);
        // Claude's own helpers have no type, and are not agents.
        script.run(
            "SubagentStop",
            r#"{"session_id":"s","agent_id":"h1","agent_type":""}"#,
            None,
        );

        let listed = |ids: &[(&str, &str)]| {
            let items: Vec<String> = ids
                .iter()
                .map(|(id, kind)| {
                    format!(
                        r#"{{"id":"{id}","type":"{kind}","status":"running","agent_type":"x"}}"#
                    )
                })
                .collect();
            format!(r#""background_tasks":[{}]"#, items.join(","))
        };
        // The list decides: a1 is gone without a word, a3 was missed.
        let list = listed(&[("a2", "subagent"), ("a3", "subagent"), ("sh", "shell")]);
        let stop = script.fire("Stop", &list);
        assert_eq!(stop.status, "done");
        assert_eq!(running(&stop), ["a2", "a3"]);
        assert_eq!(stop.shells, 1);
        // An agent stopping is still in the list of its own event.
        let gone = script.fire(
            "SubagentStop",
            &format!(r#""agent_id":"a2","agent_type":"x",{list}"#),
        );
        assert_eq!((gone.status.as_str(), running(&gone)), ("done", vec!["a3"]));
        let end = script.fire("Stop", r#""background_tasks":[]"#);
        assert_eq!((running(&end), end.shells), (vec![], 0));
    }

    /// Esc ends the agents the turn was waiting for without a word, and leaves
    /// the ones running on their own.
    #[cfg(unix)]
    #[test]
    fn the_script_forgets_the_agents_esc_ended() {
        let Some(script) = Script::new() else {
            return;
        };
        script.fire("UserPromptSubmit", "");
        for id in ["fg", "bg"] {
            script.fire(
                "SubagentStart",
                &format!(r#""agent_id":"{id}","agent_type":"Explore""#),
            );
        }
        let launched = script.fire(
            "PostToolUse",
            r#""tool_name":"Agent","tool_response":{"status":"async_launched","agentId":"bg"}"#,
        );
        assert_eq!(running(&launched), ["fg", "bg"]);
        script.fire(
            "PermissionRequest",
            r#""agent_id":"fg","agent_type":"Explore","tool_name":"Bash","tool_input":{"command":"ls"}"#,
        );
        let esc = script.fire("Interrupt", "");
        assert_eq!((esc.status.as_str(), &esc.ask), ("idle", &None));
        assert_eq!(running(&esc), ["bg"]);
        assert_eq!(running(&script.fire("UserPromptSubmit", "")), ["bg"]);
        // Listed at a turn's end, it runs on its own too.
        script.fire(
            "Stop",
            r#""background_tasks":[{"id":"late","type":"subagent","status":"running"}]"#,
        );
        assert_eq!(running(&script.fire("Interrupt", "")), ["late"]);
    }

    /// Esc stops the turn, not the teammates. What is asked stays the user's own.
    #[cfg(unix)]
    #[test]
    fn the_script_keeps_teammates_and_secrets() {
        use std::os::unix::fs::PermissionsExt;
        let Some(script) = Script::new() else {
            return;
        };
        script.fire("UserPromptSubmit", "");
        script.fire("SubagentStart", r#""agent_id":"abob-1","agent_type":"bob""#);
        let list = r#""background_tasks":[{"id":"t1","type":"teammate","status":"running"}]"#;
        assert_eq!(running(&script.fire("Interrupt", "")), ["abob-1"]);
        script.fire("Stop", list);
        assert_eq!(running(&script.fire("Interrupt", "")), ["abob-1"]);
        let file = script.home.path().join(".config/forestui/live/s.json");
        let mode = std::fs::metadata(&file).unwrap().permissions().mode();
        assert_eq!(mode & 0o777, 0o600);
    }

    /// A question about a huge script reaches the user as fast as any other.
    #[cfg(unix)]
    #[test]
    fn the_script_is_quick_about_a_long_command() {
        let Some(script) = Script::new() else {
            return;
        };
        let long = "word ".repeat(20_000);
        let start = std::time::Instant::now();
        let asked = script.fire(
            "PermissionRequest",
            &format!(r#""tool_name":"Bash","tool_input":{{"command":"{long}"}}"#),
        );
        assert_eq!(asked.ask.unwrap().text.len(), 200);
        assert!(start.elapsed().as_secs() < 2, "{:?}", start.elapsed());
    }

    /// A teammate is listed as running even while it idles, and under an id
    /// of its own; a workflow's agents are not listed at all.
    #[cfg(unix)]
    #[test]
    fn the_script_counts_teammates_and_workflow_agents_by_their_events() {
        let Some(script) = Script::new() else {
            return;
        };
        script.fire("UserPromptSubmit", "");
        let bob = r#""agent_id":"abob-24af","agent_type":"bob""#;
        let list = r#""background_tasks":[{"id":"t26","type":"teammate","status":"running"}]"#;
        script.fire("SubagentStart", bob);
        let working = script.fire("Stop", list);
        assert_eq!(running(&working), ["abob-24af"]);
        let idle = script.fire("SubagentStop", &format!("{bob},{list}"));
        assert!(idle.agents.is_empty());
        let later = script.fire("Stop", list);
        assert!(later.agents.is_empty(), "an idle teammate is not running");

        script.fire(
            "SubagentStart",
            r#""agent_id":"w1","agent_type":"workflow-subagent""#,
        );
        let flow = script.fire(
            "Stop",
            r#""background_tasks":[{"id":"wf","type":"workflow","status":"running","name":"nap"}]"#,
        );
        assert_eq!(running(&flow), ["wf", "w1"]);
        let done = script.fire("Stop", r#""background_tasks":[]"#);
        assert!(done.agents.is_empty());
    }

    /// What is asked, and by whom: the main conversation moving on closes its
    /// own question, never a subagent's.
    #[cfg(unix)]
    #[test]
    fn the_script_keeps_what_is_asked() {
        let Some(script) = Script::new() else {
            return;
        };
        script.fire("UserPromptSubmit", "");
        let asked = script.fire(
            "PermissionRequest",
            "\"tool_name\":\"Bash\",\"tool_input\":{\"command\":\"make \\\"a b\\\"\\n\\tcheck\",\"description\":\"d\"}",
        );
        let ask = asked.ask.expect("an ask");
        assert_eq!(
            (ask.kind.as_str(), ask.tool.as_str()),
            ("permission", "Bash")
        );
        assert_eq!(ask.text, "make \"a b\" check", "one clean line");
        assert!(ask.at > 1_700_000_000_000, "ms since the epoch: {}", ask.at);
        let answered = script.fire("PostToolUse", r#""tool_name":"Bash""#);
        assert_eq!((answered.status.as_str(), answered.ask), ("working", None));

        let question = script.fire(
            "PermissionRequest",
            r#""tool_name":"AskUserQuestion","tool_input":{"questions":[{"question":"Which one?"}]}"#,
        );
        assert_eq!(question.status, "question");
        assert_eq!(question.ask.unwrap().text, "Which one?");
        let next = script.fire("UserPromptSubmit", "");
        assert_eq!((next.status.as_str(), next.ask), ("working", None));

        // A subagent asks, and the main turn ends meanwhile.
        let agent = r#""agent_id":"a1","agent_type":"general-purpose""#;
        let list = r#""background_tasks":[{"id":"a1","type":"subagent","status":"running","agent_type":"general-purpose"}]"#;
        script.fire("SubagentStart", agent);
        script.fire(
            "PermissionRequest",
            &format!(r#"{agent},"tool_name":"Bash","tool_input":{{"command":"ls"}}"#),
        );
        let still = script.fire("Stop", list);
        assert_eq!(still.status, "permission");
        assert_eq!(still.ask.unwrap().text, "ls");
        // The main conversation using the same tool answers nothing.
        assert_eq!(
            script.fire("PostToolUse", r#""tool_name":"Bash""#).status,
            "permission"
        );
        let approved = script.fire("PostToolUse", &format!(r#"{agent},"tool_name":"Bash""#));
        assert_eq!(approved.status, "done", "back to what the main turn said");
        assert_eq!(running(&approved), ["a1"]);

        // Denied, and the agent gives up: its question goes with it.
        script.fire(
            "PermissionRequest",
            &format!(r#"{agent},"tool_name":"Bash","tool_input":{{"command":"ls"}}"#),
        );
        let over = script.fire("SubagentStop", &format!("{agent},{list}"));
        assert_eq!((over.status.as_str(), over.ask), ("done", None));
    }

    #[cfg(unix)]
    #[test]
    fn the_script_says_why_a_turn_failed() {
        let Some(script) = Script::new() else {
            return;
        };
        let failed = script.fire("StopFailure", r#""error":"rate_limit""#);
        assert_eq!(
            (failed.status.as_str(), failed.error.as_str()),
            ("error", "rate_limit")
        );
        // Nobody has looked yet when Claude reports itself idle.
        let later = script.fire("Notification", "");
        assert_eq!(
            (later.status.as_str(), later.error.as_str()),
            ("idle", "rate_limit")
        );
        let next = script.fire("UserPromptSubmit", "");
        assert_eq!(next.error, "");
    }

    #[test]
    fn a_missing_live_dir_reads_as_no_heartbeats() {
        assert!(read_heartbeat_records(Path::new("/nowhere/forestui-live")).is_empty());
        assert!(read_claude_records(Path::new("/nowhere/claude-sessions")).is_empty());
    }

    /// The shipped `heartbeat.sh`, run for real with `ps` and `tmux` faked on
    /// PATH: the pid walk needs an ancestor that claims to be claude, and a
    /// test must never speak to a real tmux server.
    #[cfg(unix)]
    struct Script {
        home: tempfile::TempDir,
        path: PathBuf,
    }

    #[cfg(unix)]
    impl Script {
        /// `None` where there is no `jq` to run it with.
        fn new() -> Option<Self> {
            use std::os::unix::fs::PermissionsExt;
            if std::process::Command::new("jq")
                .arg("--version")
                .output()
                .is_err()
            {
                eprintln!("jq not installed; skipping the script test");
                return None;
            }
            let home = tempfile::tempdir().unwrap();
            let bin = home.path().join("bin");
            std::fs::create_dir_all(&bin).unwrap();
            let script = bin.join("heartbeat.sh");
            std::fs::write(
                &script,
                include_str!("../../assets/claude-plugin/heartbeat.sh"),
            )
            .unwrap();
            // A fake ps: every ancestry query answers pid 4242, whose command is
            // claude — so the walk terminates on the first hop.
            std::fs::write(
                bin.join("ps"),
                "#!/bin/sh\ncase \"$*\" in *ppid*) echo 4242;; *comm*) echo claude;; *lstart*) echo 'Sat  Dec 20 00:31:00 2026';; esac\n",
            )
            .unwrap();
            // A fake tmux that records its argv instead of reaching any server.
            std::fs::write(
                bin.join("tmux"),
                format!(
                    "#!/bin/sh\necho \"$@\" >> {}\n",
                    home.path().join("tmux.log").display()
                ),
            )
            .unwrap();
            for file in [&script, &bin.join("ps"), &bin.join("tmux")] {
                let mut perms = std::fs::metadata(file).unwrap().permissions();
                perms.set_mode(0o755);
                std::fs::set_permissions(file, perms).unwrap();
            }
            Some(Self { home, path: script })
        }

        fn run(&self, event: &str, input: &str, pane: Option<&str>) {
            let mut cmd = std::process::Command::new(&self.path);
            cmd.arg(event)
                .env("HOME", self.home.path())
                .env(
                    "PATH",
                    format!("{}:/usr/bin:/bin", self.home.path().join("bin").display()),
                )
                .stdin(std::process::Stdio::piped())
                .stdout(std::process::Stdio::null());
            match pane {
                Some(pane) => cmd.env("TMUX_PANE", pane),
                None => cmd.env_remove("TMUX_PANE"),
            };
            // Another test thread forking while this one had a script open
            // for writing leaves the file busy for an instant (ETXTBSY);
            // that is the test harness racing itself, so wait it out.
            let mut child = (0..50)
                .find_map(|_| match cmd.spawn() {
                    Err(error) if error.kind() == std::io::ErrorKind::ExecutableFileBusy => {
                        std::thread::sleep(std::time::Duration::from_millis(20));
                        None
                    }
                    other => Some(other),
                })
                .expect("the script stayed busy")
                .expect("the script runs");
            use std::io::Write;
            child
                .stdin
                .take()
                .unwrap()
                .write_all(input.as_bytes())
                .unwrap();
            assert!(child.wait().unwrap().success());
        }

        fn live(&self) -> PathBuf {
            self.home.path().join(".config/forestui/live")
        }

        /// Fire one event of session `s` and read what the file says then.
        fn fire(&self, event: &str, fields: &str) -> Heartbeat {
            let comma = if fields.is_empty() { "" } else { "," };
            self.run(
                event,
                &format!(r#"{{"session_id":"s","cwd":"/w"{comma}{fields}}}"#),
                None,
            );
            let raw = std::fs::read_to_string(self.live().join("s.json")).expect("a heartbeat");
            serde_json::from_str(&raw).expect("valid JSON")
        }
    }

    /// This pins the script's whole observable contract — the file it writes,
    /// the sweep on SessionEnd, the id sanitisation, and the window-stamp
    /// healing call.
    #[cfg(unix)]
    #[test]
    fn the_heartbeat_script_writes_sweeps_and_heals() {
        let Some(script) = Script::new() else {
            return;
        };
        let home = &script.home;
        let run = |event: &str, input: &str, pane: Option<&str>| script.run(event, input, pane);
        let live = script.live();

        // SessionStart writes the heartbeat, with the walked-to claude pid.
        run(
            "SessionStart",
            r#"{"session_id":"beat-1","cwd":"/w/x"}"#,
            None,
        );
        let written = std::fs::read_to_string(live.join("beat-1.json")).expect("a heartbeat");
        let parsed: Heartbeat = serde_json::from_str(&written).expect("valid JSON");
        assert_eq!(parsed.session_id, "beat-1");
        assert_eq!(parsed.pid, 4242);
        assert_eq!(parsed.cwd, "/w/x");
        assert_eq!(parsed.tmux_pane, "");
        // The claude process's start time rides along, so a reused pid can
        // be told apart — from /proc where there is one, else from ps.
        assert!(!parsed.proc_start.is_empty(), "no start time recorded");
        if !Path::new("/proc/4242/stat").exists() && !Path::new("/proc/self/stat").exists() {
            assert_eq!(parsed.proc_start, "Sat Dec 20 00:31:00 2026");
        }

        // Inside tmux, the stamp on the window is healed to this session.
        run(
            "UserPromptSubmit",
            r#"{"session_id":"beat-1","cwd":"/w/x"}"#,
            Some("%9"),
        );
        let stamped = std::fs::read_to_string(home.path().join("tmux.log")).unwrap_or_default();
        assert!(
            stamped.contains("set-option -w -t %9 @claude_session_id beat-1"),
            "no healing call: {stamped:?}"
        );

        // A hostile id cannot write outside the live directory.
        run(
            "SessionStart",
            r#"{"session_id":"../../escape","cwd":"/w"}"#,
            None,
        );
        assert!(
            !home.path().join("escape.json").exists()
                && !home.path().join(".config/escape.json").exists(),
            "a traversal id escaped the live dir"
        );

        // Every later hook reports a state, bumps the counter, and keeps the
        // pid the full write found. The walk is not repeated for these.
        let read = || -> Heartbeat {
            serde_json::from_str(&std::fs::read_to_string(live.join("beat-1.json")).unwrap())
                .unwrap()
        };
        let before = read();
        assert_eq!(before.status, "working", "UserPromptSubmit reports working");
        let report = |event: &str, input: &str| {
            run(event, input, None);
            read()
        };
        let perm = report(
            "PermissionRequest",
            r#"{"session_id":"beat-1","tool_name":"Bash"}"#,
        );
        assert_eq!(perm.status, "permission");
        assert_eq!(perm.seq, before.seq + 1);
        assert_eq!(perm.pid, 4242);
        assert_eq!(perm.cwd, "/w/x", "a status-only report keeps the cwd");
        assert_eq!(
            report(
                "PostToolUse",
                r#"{"session_id":"beat-1","tool_name":"Bash"}"#
            )
            .status,
            "working",
            "an answered permission resumes work"
        );
        let done = report("Stop", r#"{"session_id":"beat-1"}"#);
        assert_eq!(done.status, "done");
        // The race the spike caught: a PostToolUse arriving after Stop must
        // not reopen the turn.
        let late = report("PostToolUse", r#"{"session_id":"beat-1"}"#);
        assert_eq!(late.status, "done", "a late PostToolUse reopened the turn");
        assert_eq!(late.seq, done.seq, "an ignored report is not news");
        assert_eq!(
            report(
                "PermissionRequest",
                r#"{"session_id":"beat-1","tool_name":"AskUserQuestion"}"#
            )
            .status,
            "question",
            "questions arrive through PermissionRequest too"
        );
        assert_eq!(
            report("StopFailure", r#"{"session_id":"beat-1"}"#).status,
            "error"
        );
        assert_eq!(
            report("Notification", r#"{"session_id":"beat-1"}"#).status,
            "idle"
        );
        assert!(
            !live.join(".beat-1.lock").exists(),
            "every hook releases its lock"
        );

        // A compaction mid-turn restarts bookkeeping, not the work.
        report(
            "UserPromptSubmit",
            r#"{"session_id":"beat-1","cwd":"/w/x"}"#,
        );
        assert_eq!(
            report(
                "SessionStart",
                r#"{"session_id":"beat-1","source":"compact"}"#
            )
            .status,
            "working",
            "a compaction kept the turn going"
        );
        assert_eq!(
            report(
                "SessionStart",
                r#"{"session_id":"beat-1","source":"startup"}"#
            )
            .status,
            "idle"
        );

        // Parallel tools: only the waiting tool's own result ends the wait.
        report(
            "PermissionRequest",
            r#"{"session_id":"beat-1","tool_name":"Bash"}"#,
        );
        assert_eq!(
            report(
                "PostToolUse",
                r#"{"session_id":"beat-1","tool_name":"Read"}"#
            )
            .status,
            "permission",
            "another tool finishing must not hide the wait"
        );
        assert_eq!(
            report(
                "PostToolUse",
                r#"{"session_id":"beat-1","tool_name":"Bash"}"#
            )
            .status,
            "working"
        );

        // A lock a killed hook left behind is taken over, not waited out.
        let lock = live.join(".beat-1.lock");
        std::fs::create_dir_all(&lock).unwrap();
        std::fs::write(lock.join("pid"), "999999999").unwrap();
        let started = std::time::Instant::now();
        assert_eq!(report("Stop", r#"{"session_id":"beat-1"}"#).status, "done");
        assert!(
            started.elapsed() < std::time::Duration::from_secs(2),
            "a dead holder's lock must not stall the hook"
        );
        assert!(!lock.exists(), "the taken-over lock is released too");

        // A lock whose holder died before writing its pid is taken over too,
        // after a short wait — not waited out on every hook forever.
        std::fs::create_dir_all(&lock).unwrap();
        let started = std::time::Instant::now();
        assert_eq!(report("Stop", r#"{"session_id":"beat-1"}"#).status, "done");
        assert!(
            started.elapsed() < std::time::Duration::from_secs(4),
            "a pid-less lock must be taken over"
        );
        assert!(!lock.exists());

        // No cwd in the input at all still writes valid JSON.
        run("SessionStart", r#"{"session_id":"beat-2"}"#, None);
        let raw = std::fs::read_to_string(live.join("beat-2.json")).expect("written");
        let parsed: Heartbeat = serde_json::from_str(&raw).expect("valid JSON without a cwd");
        assert_eq!(parsed.cwd, "");

        // SessionEnd sweeps the heartbeat away.
        run("SessionEnd", r#"{"session_id":"beat-1"}"#, None);
        assert!(!live.join("beat-1.json").exists(), "SessionEnd must sweep");
    }

    fn claude_proc(ppid: u32) -> Proc {
        Proc {
            ppid,
            comm: "claude".into(),
            args: "claude --remote-control".into(),
            ..Proc::default()
        }
    }

    fn shell_proc(ppid: u32) -> Proc {
        Proc {
            ppid,
            comm: "zsh".into(),
            args: "-zsh".into(),
            ..Proc::default()
        }
    }

    fn record(source: Source, pid: u32, sid: &str, written_ms: u64) -> Record {
        Record {
            source,
            pid,
            session_id: sid.into(),
            written_ms,
            start_key: None,
            started_ms: None,
            state: AgentState::Idle,
            details: Details::default(),
            status: None,
            seq: 0,
            cwd: String::new(),
            file: None,
        }
    }

    fn pane(pane_id: &str, pane_pid: u32, window: &str, index: &str, stamp: &str) -> Pane {
        Pane {
            pane_id: pane_id.into(),
            pane_pid,
            window_id: window.into(),
            window_index: index.into(),
            window_name: format!("name{window}"),
            stamp: stamp.into(),
        }
    }

    fn by_id(resolved: &Resolved) -> HashMap<&str, &LiveSession> {
        resolved
            .sessions
            .iter()
            .map(|s| (s.session_id.as_str(), s))
            .collect()
    }

    /// The core promise: a record is only as good as its process. Dead,
    /// reused-by-something-else and reused-by-another-claude pids are all
    /// stale; only the process the record was written for holds.
    #[test]
    fn a_record_holds_only_while_its_own_process_runs() {
        let mut reused = claude_proc(1);
        reused.start_key = Some("999".into());
        let mut same = claude_proc(1);
        same.start_key = Some("500".into());
        let procs = HashMap::from([
            (20u32, shell_proc(1)), // pid reused by a shell
            (30, reused),           // pid reused by a later claude
            (40, same),             // the very process
        ]);
        let mut at_30 = record(Source::Heartbeat, 30, "reused", 1);
        at_30.start_key = Some("500".into());
        let mut at_40 = record(Source::Heartbeat, 40, "same", 1);
        at_40.start_key = Some("500".into());
        let records = vec![
            record(Source::Heartbeat, 10, "dead", 1),
            record(Source::Heartbeat, 20, "shell", 1),
            at_30,
            at_40,
        ];
        let resolved = resolve(&procs, &records, &[], 0);
        let live = by_id(&resolved);
        assert_eq!(live.len(), 1, "{live:?}");
        assert!(live.contains_key("same"));
        assert_eq!(resolved.stale, vec![0, 1, 2]);
    }

    /// Claude's registry carries when its session started; a process that
    /// started later than that is a different process on a reused pid.
    #[test]
    fn a_process_younger_than_its_record_is_not_its_process() {
        let now = 1_000_000_000u64;
        let mut young = claude_proc(1);
        young.age_secs = Some(10); // started at now - 10s
        let mut old = claude_proc(1);
        old.age_secs = Some(3_600); // started an hour ago
        let procs = HashMap::from([(1u32, young), (2, old)]);
        let mut a = record(Source::Claude, 1, "a", now);
        a.started_ms = Some(now - 600_000); // ten minutes ago: before the process
        let mut b = record(Source::Claude, 2, "b", now);
        b.started_ms = Some(now - 3_598_000); // two seconds after it started
        let resolved = resolve(&procs, &[a, b], &[], now);
        let live = by_id(&resolved);
        assert!(!live.contains_key("a"), "a reused pid passed");
        assert!(live.contains_key("b"));
    }

    /// Two records on one process name different sessions right after a
    /// `/clear`: the one written last says what it runs now. The heartbeat
    /// still gives the detailed state when it agrees.
    #[test]
    fn the_newest_record_names_the_session_and_the_heartbeat_details_it() {
        let procs = HashMap::from([(7u32, claude_proc(1)), (8, claude_proc(1))]);
        let mut old_beat = record(Source::Heartbeat, 7, "before-clear", 100);
        old_beat.state = AgentState::Done;
        let mut claude = record(Source::Claude, 7, "after-clear", 200);
        claude.status = Some((ClaudeStatus::Busy, 200));
        claude.cwd = "/w/a".into();
        // Process 8: both agree; the heartbeat's detail wins over Claude's
        // coarse busy/idle.
        let mut beat = record(Source::Heartbeat, 8, "agreed", 300);
        beat.state = AgentState::Permission;
        beat.seq = 4;
        let mut coarse = record(Source::Claude, 8, "agreed", 400);
        // Older than the heartbeat's question: it has not caught up.
        coarse.status = Some((ClaudeStatus::Busy, 250));
        let resolved = resolve(&procs, &[old_beat, claude, beat, coarse], &[], 0);
        let live = by_id(&resolved);
        assert!(!live.contains_key("before-clear"));
        assert_eq!(live["after-clear"].activity.state, AgentState::Working);
        assert_eq!(live["after-clear"].cwd, "/w/a");
        assert_eq!(live["agreed"].activity.state, AgentState::Permission);
        assert_eq!(live["agreed"].seq, 4);
        assert!(
            resolved.stale.is_empty(),
            "a superseded record is not stale"
        );
    }

    /// Where a session runs is read off the process tree: up from claude to
    /// a pane of ours. Not ours, or no pane at all, is elsewhere.
    #[test]
    fn the_process_tree_places_each_session() {
        let procs = HashMap::from([
            (100u32, shell_proc(1)), // pane %1's shell
            (101, claude_proc(100)), // claude under it
            (200, shell_proc(1)),    // a shell in another tmux session
            (201, claude_proc(200)),
            (300, claude_proc(1)), // no tmux at all
            (400, shell_proc(1)),  // pane %4's shell
            (401, shell_proc(400)),
            (402, claude_proc(401)), // two levels down
        ]);
        let panes = vec![
            pane("%1", 100, "@1", "3", ""),
            pane("%4", 400, "@4", "5", ""),
        ];
        let records = vec![
            record(Source::Heartbeat, 101, "ours", 1),
            record(Source::Heartbeat, 201, "other-tmux", 1),
            record(Source::Claude, 300, "no-tmux", 1),
            record(Source::Claude, 402, "deep", 1),
        ];
        let resolved = resolve(&procs, &records, &panes, 0);
        let live = by_id(&resolved);
        assert_eq!(
            live["ours"].place,
            LivePlace::Window {
                window_id: "@1".into(),
                window_name: "name@1".into()
            }
        );
        assert_eq!(live["ours"].pane, "%1");
        assert_eq!(live["ours"].window_index, "3");
        assert_eq!(live["other-tmux"].place, LivePlace::Elsewhere { pid: 201 });
        assert_eq!(live["no-tmux"].place, LivePlace::Elsewhere { pid: 300 });
        assert_eq!(live["deep"].pane, "%4");
    }

    /// Ctrl-Z stops the process; it is still live (`fg` continues it), and
    /// says it is suspended.
    #[test]
    fn a_stopped_claude_is_live_and_suspended() {
        let mut stopped = claude_proc(1);
        stopped.stopped = true;
        let procs = HashMap::from([(5u32, stopped), (6, claude_proc(1))]);
        let records = vec![
            record(Source::Heartbeat, 5, "paused", 1),
            record(Source::Heartbeat, 6, "running", 1),
        ];
        let resolved = resolve(&procs, &records, &[], 0);
        let live = by_id(&resolved);
        assert!(live["paused"].suspended);
        assert!(!live["running"].suspended);
    }

    /// Two processes on one session id are both reported, the one in a
    /// forestui window first; two in our windows give two windows to go to.
    #[test]
    fn duplicates_are_all_reported_with_ours_first() {
        let procs = HashMap::from([
            (10u32, shell_proc(1)),
            (11, claude_proc(10)),
            (20, shell_proc(1)),
            (21, claude_proc(20)),
            (30, claude_proc(1)),
        ]);
        let panes = vec![pane("%1", 10, "@1", "1", ""), pane("%2", 20, "@2", "2", "")];
        // The elsewhere copy is the newest, and still not the primary.
        let records = vec![
            record(Source::Claude, 30, "twice", 900),
            record(Source::Claude, 11, "twice", 100),
        ];
        let resolved = resolve(&procs, &records, &panes, 0);
        let twice = by_id(&resolved)["twice"];
        assert!(twice.duplicated());
        assert_eq!(twice.pid, 11);
        assert!(matches!(twice.place, LivePlace::Window { .. }));
        assert_eq!(twice.others.len(), 1);
        assert_eq!(twice.others[0].place, LivePlace::Elsewhere { pid: 30 });

        let records = vec![
            record(Source::Claude, 11, "both", 1),
            record(Source::Claude, 21, "both", 2),
        ];
        let resolved = resolve(&procs, &records, &panes, 0);
        let both = by_id(&resolved)["both"];
        let windows: Vec<String> = both.copies().map(|c| c.window_index).collect();
        assert_eq!(windows, vec!["2", "1"], "newest first among equals");
    }

    /// With no record at all (no plugin, a Claude too old to keep a
    /// registry), a claude process in a stamped forestui window takes the
    /// stamp's session. A process a record covers is not counted twice, and
    /// a bare `node` with nothing behind it is not taken for Claude.
    #[test]
    fn a_stamp_names_an_unrecorded_claude_in_its_window() {
        let procs = HashMap::from([
            (10u32, shell_proc(1)),
            (11, claude_proc(10)),
            (20, shell_proc(1)),
            (
                21,
                Proc {
                    ppid: 20,
                    comm: "node".into(),
                    args: "node server.js".into(),
                    ..Proc::default()
                },
            ),
            (30, shell_proc(1)),
            (31, claude_proc(30)),
            (40, shell_proc(1)), // a stamp whose Claude exited: a bare shell
        ]);
        let panes = vec![
            pane("%1", 10, "@1", "1", "stamped"),
            pane("%2", 20, "@2", "2", "node-window"),
            pane("%3", 30, "@3", "3", "stale-stamp"),
            pane("%4", 40, "@4", "4", "exited"),
        ];
        // Process 31 has a record naming its real session.
        let records = vec![record(Source::Heartbeat, 31, "real", 1)];
        let resolved = resolve(&procs, &records, &panes, 0);
        let live = by_id(&resolved);
        assert!(live.contains_key("stamped"));
        assert_eq!(live["stamped"].pid, 11);
        assert!(!live.contains_key("node-window"), "a bare node passed");
        assert!(
            !live.contains_key("stale-stamp"),
            "the record outranks the stamp"
        );
        assert!(live.contains_key("real"));
        assert!(!live.contains_key("exited"), "a shell prompt holds nothing");
    }

    #[test]
    fn claude_registry_entries_read_field_by_field() {
        let value: serde_json::Value = serde_json::from_str(
            r#"{"pid":58944,"sessionId":"s-1","cwd":"/w/f","startedAt":1000,
                "procStart":"312513828","updatedAt":5000,"status":"busy",
                "statusUpdatedAt":4000,"future":{"x":1}}"#,
        )
        .unwrap();
        let rec = claude_record(&value, 3000).expect("parses");
        assert_eq!(rec.pid, 58944);
        assert_eq!(rec.session_id, "s-1");
        assert_eq!(rec.cwd, "/w/f");
        assert_eq!(rec.started_ms, Some(1000));
        assert_eq!(rec.written_ms, 5000);
        assert_eq!(rec.status.map(|(s, _)| s), Some(ClaudeStatus::Busy));
        assert_eq!(rec.seq, 4000);
        if cfg!(target_os = "linux") {
            assert_eq!(rec.start_key.as_deref(), Some("312513828"));
        }
        // The file rewritten later than its time says: the file wins.
        assert_eq!(claude_record(&value, 9000).unwrap().written_ms, 9000);
        // Old entries carry only the basics.
        let old: serde_json::Value =
            serde_json::from_str(r#"{"pid":2966,"sessionId":"s-2","status":"shell"}"#).unwrap();
        let rec = claude_record(&old, 10).expect("parses");
        assert_eq!(rec.status, Some((ClaudeStatus::Shell, 10)));
        assert_eq!(rec.start_key, None);
        assert_eq!(rec.written_ms, 10);
        // Without the two fields that matter, it is not a record.
        for bad in [
            r#"{"sessionId":"s"}"#,
            r#"{"pid":1}"#,
            r#"{"pid":1,"sessionId":""}"#,
        ] {
            let value: serde_json::Value = serde_json::from_str(bad).unwrap();
            assert!(claude_record(&value, 0).is_none(), "{bad}");
        }
    }

    #[test]
    fn claude_registry_folder_reads_and_is_never_written() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("12.json"), r#"{"pid":12,"sessionId":"a"}"#).unwrap();
        std::fs::write(dir.path().join("13.json"), "not json").unwrap();
        std::fs::write(dir.path().join("12.abc.key"), "secret").unwrap();
        let records = read_claude_records(dir.path());
        assert_eq!(records.len(), 1);
        assert_eq!(records[0].session_id, "a");
        // Stale, even: Claude's files are Claude's.
        let resolved = resolve(&HashMap::new(), &records, &[], 0);
        sweep(&records, &resolved.stale);
        assert!(dir.path().join("12.json").exists());
        assert!(dir.path().join("13.json").exists());
    }

    #[test]
    fn ps_columns_parse() {
        assert_eq!(parse_etime("05"), Some(5));
        assert_eq!(parse_etime("01:05"), Some(65));
        assert_eq!(parse_etime("02:01:05"), Some(7_265));
        assert_eq!(parse_etime("3-02:01:05"), Some(3 * 86_400 + 7_265));
        assert_eq!(parse_etime("x"), None);
        let procs = parse_base(
            "  1     0 Ss   10-00:00:01\n 42     1 T+   00:07\n 43     1 Z    00:09\njunk\n",
        );
        assert_eq!(procs.len(), 2, "a zombie is no process");
        assert!(procs[&42].stopped);
        assert!(!procs[&1].stopped);
        assert_eq!(procs[&42].ppid, 1);
        assert_eq!(procs[&42].age_secs, Some(7));
        assert_eq!(
            parse_column("  7 /Applications/My App.app/x --flag\n"),
            vec![(7, "/Applications/My App.app/x --flag".to_string())]
        );
    }

    /// A `/proc/<pid>/stat` line reads like `ps` would: parent, stopped,
    /// age, start key — and a zombie is no process.
    #[test]
    fn proc_stat_lines_read_like_ps() {
        // Fields after the name: state, ppid, then 17 more, then the start.
        let line = |state: &str| {
            let mid = (5..=21)
                .map(|n| n.to_string())
                .collect::<Vec<_>>()
                .join(" ");
            format!("42 (a (weird) name) {state} 7 {mid} 5000 rest")
        };
        let proc = parse_proc_stat(&line("T"), 100, 1_000, 1_100).expect("parses");
        assert_eq!(proc.ppid, 7);
        assert!(proc.stopped);
        assert_eq!(proc.comm, "a (weird) name");
        assert_eq!(proc.start_key.as_deref(), Some("5000"));
        // Started 50s after a boot at 1000; it is now 1100.
        assert_eq!(proc.age_secs, Some(50));
        assert!(parse_proc_stat(&line("S"), 100, 1_000, 1_100).is_some_and(|p| !p.stopped));
        assert!(parse_proc_stat(&line("Z"), 100, 1_000, 1_100).is_none());
        assert!(parse_proc_stat("garbage", 100, 1_000, 1_100).is_none());
    }

    /// The real table, read-only: this very test process is in it, with its
    /// parent, its command line, and the start key `start_keys` would give.
    #[cfg(target_os = "linux")]
    #[test]
    fn the_proc_table_finds_this_process() {
        let table = proc_table().expect("/proc reads");
        let me = std::process::id();
        let proc = table.get(&me).expect("this process is listed");
        // SAFETY: `getppid` takes no arguments and cannot fail.
        let parent = unsafe { libc::getppid() };
        assert_eq!(i64::from(proc.ppid), i64::from(parent));
        assert!(!proc.args.is_empty());
        assert_eq!(proc.start_key, start_keys(&[me]).remove(&me));
    }

    /// The command name in `/proc/<pid>/stat` may hold spaces and `)`.
    #[test]
    fn the_proc_start_field_survives_awkward_command_names() {
        let fields = (3..=22)
            .map(|n| n.to_string())
            .collect::<Vec<_>>()
            .join(" ");
        assert_eq!(
            proc_stat_start(&format!("123 (we) ird (name) {fields} 23 24")).as_deref(),
            Some("22")
        );
        assert_eq!(proc_stat_start("garbage"), None);
        assert_eq!(
            squeeze(" Sat  Dec 20 00:31:00 2026 "),
            "Sat Dec 20 00:31:00 2026"
        );
    }

    #[test]
    fn panes_parse_with_awkward_window_names() {
        let panes =
            parse_panes("%1\t100\t@1\t3\tsid\tname with\ttab \\$x\n%2\tnot-a-pid\t@2\t4\t\tx\n");
        assert_eq!(panes.len(), 1);
        assert_eq!(panes[0].pane_pid, 100);
        assert_eq!(panes[0].window_index, "3");
        assert_eq!(panes[0].stamp, "sid");
        assert_eq!(panes[0].window_name, "name with\ttab $x");
    }
}
