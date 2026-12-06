//! The agent status engine: everything between "a hook wrote a word" and "the
//! tab shows a spinner".
//!
//! It is the only place that decides anything. The plugin reports, tmux
//! displays, and this folds both into one picture each time something moves:
//!
//! - **Reports** arrive through the live scan (heartbeat files). A `stat` of
//!   the heartbeat directory on every tick notices a write within ~100ms and
//!   asks for a scan.
//! - **tmux events** arrive over the control connection: a window switch
//!   clears a tick the instant it happens; window and client changes ask for
//!   a fresh scan or a fresh view of who is looking at what.
//! - **Screen checks** cover what hooks cannot see. While a session is taken
//!   to be working or waiting, its pane is read once a second for Claude's
//!   spinner line, its input box, or a dialog (see `agent_status::classify`).
//! - **The spinner** turns on the wall clock at the user's chosen speed; each
//!   new frame is pushed to the windows that are spinning.
//!
//! What tmux is told is diffed against what it was last told
//! ([`Applied`]), so a frame that changes nothing sends nothing.

use std::collections::{HashMap, HashSet};
use std::time::{Duration, Instant, SystemTime};

use super::App;
use crate::agent_status::{
    Indicator, Screen, Tracker, classify, frame_at, ring_shown, rotation_slot, shown, speed,
    spinner,
};
use crate::event::AppEvent;
use crate::services::live::LivePlace;
use crate::services::tmux_control::{self, Notice};
use crate::services::tmux_status as ts;

/// Background results and tmux events for the engine.
#[derive(Debug)]
pub enum AgentEvent {
    /// The engine's own 50ms clock (see `event::start`).
    Tick,
    /// Something tmux pushed over the control connection.
    Tmux(Notice),
    /// Who is looking at what, freshly read — on the connection with this
    /// generation (a read that outlived its connection is dropped).
    View(Box<TmuxView>, u64),
    /// What a previous run left on this session's windows: windows carrying
    /// forestui's formats, and unseen flags to restore.
    Seed {
        managed: Vec<String>,
        unseen: Vec<(String, Indicator)>,
        generation: u64,
    },
    /// Screen checks: per session, what its pane shows (`None` when the pane
    /// did not look like Claude's) and a digest of the pane's text, to tell a
    /// pane still being written to from one that went still.
    Screens(Vec<(String, Option<Screen>, u64)>, u64),
}

/// tmux's answer to "who is looking at what".
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct TmuxView {
    /// The sessions in forestui's own session group (just its own session
    /// when there is no group) — the ones whose terminals show forestui.
    pub group: Vec<String>,
    /// Every session's current window.
    pub active: HashMap<String, String>,
    /// Sessions a person is looking at: a real (non-control) client is
    /// attached and, where tmux tracks focus, its terminal has the focus.
    pub watched: HashSet<String>,
}

/// What forestui last told tmux about one window. Every field starts out
/// unknown (`None`), not "empty": after a reconnect or a crashed run, tmux
/// may still hold a frozen spinner, and "nothing to show" must then be sent
/// as an unset rather than assumed to be there already.
#[derive(Debug, Default, Clone, PartialEq)]
struct Applied {
    /// The user formats the injected copies were built from.
    formats: Option<(String, String)>,
    icon: Option<String>,
    glyph: Option<String>,
    unseen: Option<String>,
}

/// How often a working or waiting session's screen is read.
const SCREEN_CHECK: Duration = Duration::from_secs(1);
/// How often the view is re-read while anything could need a "seen"
/// decision — focus changes are the one thing tmux does not push.
const VIEW_POLL: Duration = Duration::from_secs(1);
/// Ghostty drops a progress state after ~15s without a repeat.
const PROGRESS_REFRESH: Duration = Duration::from_secs(10);
const RECONNECT_FIRST: Duration = Duration::from_millis(100);
const RECONNECT_MAX: Duration = Duration::from_secs(5);
/// A connection that ended sooner than this did not really work, so the next
/// attempt backs off instead of retrying at once — a tmux that refuses the
/// attach must not be hammered twenty times a second.
const CONNECTION_PROVEN: Duration = Duration::from_secs(3);
/// How long after a report a session's screen keeps being checked even when
/// it reads as finished: work can resume without a hook (a compaction
/// resets the report to idle mid-turn; a blocking Stop hook sends Claude
/// back to work).
const RECENT_REPORT: Duration = Duration::from_secs(30);
/// How long a report must stand before a finished session's screen may
/// overrule it (see `Tracker::screen`).
const REPORT_SETTLE: Duration = Duration::from_secs(3);

/// What one window should show: its most urgent indicator, and the unseen
/// flag to persist with the session it belongs to.
type Desired = (Option<Indicator>, Option<(Indicator, String)>);

/// The engine's state, owned by [`App`].
#[derive(Debug, Default)]
pub struct Agents {
    pub tracker: Tracker,
    /// The spinner frame last drawn.
    pub frame: usize,
    /// The rotation slot last drawn: which indicator every rotating summary
    /// (outer title, sidebar rows, progress ring) is on.
    pub slot: usize,
    generation: Option<u64>,
    connected_at: Option<Instant>,
    reconnect_at: Option<Instant>,
    reconnect_delay: Duration,
    /// When each session last sent a new report.
    report_times: HashMap<String, Instant>,
    /// forestui's own pane — the control connection's attach target and the
    /// pane whose subscriptions read the user's global formats.
    own_pane: Option<String>,
    /// The window holding forestui's own pane. It is never given icons, even
    /// when a Claude session runs in one of its panes: it is not an agent's
    /// tab, and it is the window the format subscriptions are evaluated on —
    /// formatting it would feed the injected copy back in as the user's
    /// format, adding one more icon on every round.
    own_window: Option<String>,
    view: Option<TmuxView>,
    /// The user's global `window-status-format` and
    /// `window-status-current-format`, as the subscriptions last read them.
    base_formats: (Option<String>, Option<String>),
    applied: HashMap<String, Applied>,
    /// Sessions told to put `@forestui_outer` into the outer terminal title.
    outer_sessions: HashSet<String>,
    outer_prefix: Option<String>,
    /// The `set-titles-string` those sessions were last given — it changes
    /// with the hostname setting.
    outer_format: Option<String>,
    progress: (u8, u8),
    progress_sent: Option<Instant>,
    /// Whether forestui's own pane was given `allow-passthrough all` on the
    /// current connection (the progress ring needs it).
    passthrough: bool,
    /// Bytes for forestui's own terminal (the OSC 9;4 passthrough), written
    /// by the main loop after the next frame.
    terminal_out: String,
    live_dir_mtime: Option<SystemTime>,
    /// A report landed while a scan was already running; scan again after.
    rescan: bool,
    last_screen_check: Option<Instant>,
    screen_in_flight: bool,
    last_view_poll: Option<Instant>,
    view_in_flight: bool,
    /// Which sidebar row each live session belongs to (a repository or
    /// worktree id), by its working directory. Worked out when the live
    /// picture changes, never while drawing — it resolves paths on disk.
    owners: HashMap<String, uuid::Uuid>,
    /// The last screen check's digest per session.
    screen_digests: HashMap<String, u64>,
    /// Claude windows forestui just opened, managed before the live scan
    /// sees Claude running in them (its shell starts first). Dropped once a
    /// scan claims the window, or after [`PENDING_GRACE`].
    pending: HashMap<String, Instant>,
}

/// How long a just-opened Claude window is treated as one without the live
/// scan's confirmation — long enough for Claude to start and stamp it.
const PENDING_GRACE: Duration = Duration::from_secs(20);

impl Agents {
    /// Bytes waiting for forestui's own terminal.
    pub fn take_terminal_output(&mut self) -> String {
        std::mem::take(&mut self.terminal_out)
    }

    /// Whether `window` is on a screen someone is looking at.
    fn viewed(&self, window: &str) -> bool {
        self.view.as_ref().is_some_and(|view| {
            view.active
                .iter()
                .any(|(session, active)| active == window && view.watched.contains(session))
        })
    }
}

/// forestui's own pane, which every tmux target here resolves from.
fn own_pane() -> Option<String> {
    std::env::var("TMUX_PANE").ok().filter(|p| !p.is_empty())
}

fn send(args: &[String]) {
    let refs: Vec<&str> = args.iter().map(String::as_str).collect();
    tmux_control::send(&refs);
}

impl App {
    /// Open the control connection. Every other tmux call goes through it,
    /// so this runs first thing on startup.
    pub(super) fn agents_start(&mut self) {
        if !crate::services::tmux::is_inside_tmux() {
            return;
        }
        if let Some(version) = tmux_control::check_version() {
            // Every call now runs its own process, as before control mode;
            // the status needs the connection's events and is off.
            self.notify(
                format!("{version} is older than 3.2: agent status is off (everything else works)"),
                crate::event::Severity::Warning,
            );
            return;
        }
        self.agents_connect();
    }

    fn agents_connect(&mut self) {
        let Some(pane) = own_pane() else {
            return;
        };
        let tx = self.tx.clone();
        let connected = tmux_control::connect(&pane, move |notice| {
            tx.send(AppEvent::Agents(AgentEvent::Tmux(notice)));
        });
        let Some(generation) = connected else {
            // tmux would not start. Try again with backoff; until then every
            // tmux call answers as unreachable, as a failed process did.
            let delay = (self.agents.reconnect_delay * 2).clamp(RECONNECT_FIRST, RECONNECT_MAX);
            self.agents.reconnect_delay = delay;
            self.agents.reconnect_at = Some(Instant::now() + delay);
            return;
        };
        let agents = &mut self.agents;
        agents.generation = Some(generation);
        agents.connected_at = Some(Instant::now());
        agents.reconnect_at = None;
        agents.own_pane = Some(pane.clone());
        agents.own_window =
            tmux_control::run(&["display-message", "-p", "-t", &pane, "#{window_id}"])
                .map(|id| id.trim().to_string())
                .filter(|id| !id.is_empty());
        // A new connection knows nothing of what the old one set; resending
        // everything is cheap and idempotent.
        agents.applied.clear();
        agents.outer_sessions.clear();
        agents.outer_prefix = None;
        agents.outer_format = None;
        agents.view = None;
        agents.passthrough = false;

        // The user's formats, read on forestui's own pane: its window is never
        // managed, so these always show the global value — and a .tmux.conf
        // reload changes them, which re-copies every Claude window.
        tmux_control::send(&[
            "refresh-client",
            "-B",
            &format!("fui-wsf:{pane}:#{{window-status-format}}"),
        ]);
        tmux_control::send(&[
            "refresh-client",
            "-B",
            &format!("fui-wscf:{pane}:#{{window-status-current-format}}"),
        ]);
        self.agents_seed(&pane, generation);
        self.agents_refresh_view();
        self.scan_live_sessions();
    }

    /// Treat a window forestui just opened for Claude as a Claude window
    /// right away: its tab format from its first frame.
    pub(super) fn agents_adopt_window(&mut self, window_id: &str) {
        self.agents
            .pending
            .insert(window_id.to_string(), Instant::now());
        self.agents_sync();
        self.scan_live_sessions();
    }

    /// Read what a previous run left on this session's windows.
    fn agents_seed(&self, pane: &str, generation: u64) {
        let tx = self.tx.clone();
        let pane = pane.to_string();
        tokio::task::spawn_blocking(move || {
            let format = format!(
                "#{{window_id}}\t#{{{}}}\t#{{{}}}\t#{{@claude_session_id}}",
                ts::MANAGED,
                ts::UNSEEN
            );
            let out = tmux_control::run(&["list-windows", "-t", &pane, "-F", &format])
                .unwrap_or_default();
            let mut managed = Vec::new();
            let mut unseen = Vec::new();
            for line in out.lines() {
                let parts: Vec<&str> = line.split('\t').collect();
                let [window, is_managed, flag, session] = parts[..] else {
                    continue;
                };
                if !is_managed.is_empty() {
                    managed.push(window.to_string());
                }
                // The flag names the session it was raised for; a window now
                // holding a different session (resumed, restarted) drops it.
                if let Some((flag, owner)) = ts::unseen_from_value(flag)
                    && !session.is_empty()
                    && owner == session
                {
                    unseen.push((session.to_string(), flag));
                }
            }
            tx.send(AppEvent::Agents(AgentEvent::Seed {
                managed,
                unseen,
                generation,
            }));
        });
    }

    /// Re-read who is looking at what, off the loop.
    fn agents_refresh_view(&mut self) {
        if self.agents.view_in_flight || !tmux_control::connected() {
            return;
        }
        let (Some(pane), Some(generation)) = (self.agents.own_pane.clone(), self.agents.generation)
        else {
            return;
        };
        self.agents.view_in_flight = true;
        self.agents.last_view_poll = Some(Instant::now());
        let tx = self.tx.clone();
        tokio::task::spawn_blocking(move || {
            let view = read_view(&pane);
            tx.send(AppEvent::Agents(AgentEvent::View(
                Box::new(view),
                generation,
            )));
        });
    }

    /// Fold one engine event.
    pub(super) fn agents_event(&mut self, event: AgentEvent) {
        match event {
            AgentEvent::Tick => self.agents_tick(),
            AgentEvent::Tmux(notice) => self.agents_notice(notice),
            // Results read over a connection that has since ended describe a
            // tmux forestui no longer talks to (an empty view would make
            // every window "unseen"): dropped, and the in-flight flag stays
            // with the current connection's own request.
            AgentEvent::View(_, generation)
            | AgentEvent::Seed { generation, .. }
            | AgentEvent::Screens(_, generation)
                if self.agents.generation != Some(generation) => {}
            AgentEvent::View(view, _) => {
                self.agents.view_in_flight = false;
                // Sessions that left the group (a closed terminal) need no
                // title any more, and setting one on them only errors.
                self.agents
                    .outer_sessions
                    .retain(|session| view.group.contains(session));
                self.agents.view = Some(*view);
                self.agents_mark_seen();
                self.agents_sync();
            }
            AgentEvent::Seed {
                managed, unseen, ..
            } => {
                // Windows a crashed run left formatted are adopted as managed
                // with nothing known applied: the next sync either re-applies
                // them (still a Claude window) or hands them back.
                for window in managed {
                    self.agents.applied.entry(window).or_default();
                }
                for (session, flag) in unseen {
                    self.agents.tracker.seed_unseen(&session, flag);
                }
                self.agents_sync();
                self.redraw = true;
            }
            AgentEvent::Screens(results, _) => {
                self.agents.screen_in_flight = false;
                let mut changed = false;
                for (session, screen, digest) in results {
                    // No earlier capture to compare with: give it the benefit
                    // of the doubt rather than count a miss.
                    let moved = self
                        .agents
                        .screen_digests
                        .insert(session.clone(), digest)
                        .is_none_or(|previous| previous != digest);
                    let settled = self
                        .agents
                        .report_times
                        .get(&session)
                        .is_none_or(|at| at.elapsed() >= REPORT_SETTLE);
                    if let Some(screen) = screen {
                        changed |= self.agents.tracker.screen(&session, screen, moved, settled);
                    }
                }
                if changed {
                    self.agents_sync();
                    self.redraw = true;
                }
            }
        }
    }

    fn agents_notice(&mut self, notice: Notice) {
        match notice {
            Notice::WindowChanged { session, window } => {
                if let Some(view) = self.agents.view.as_mut() {
                    view.active.insert(session, window);
                }
                if self.agents_mark_seen() {
                    self.agents_sync();
                    self.redraw = true;
                }
            }
            Notice::WindowClosed { window } => {
                // tmux discards a closed window's options itself.
                self.agents.applied.remove(&window);
                self.agents.pending.remove(&window);
                self.scan_live_sessions();
            }
            Notice::WindowsChanged => self.scan_live_sessions(),
            Notice::ClientsChanged => self.agents_refresh_view(),
            Notice::Subscription { name, value } => {
                // An icon reference already in the value is forestui's own
                // copy read back (a window a crashed run left formatted) —
                // keeping it would inject a second one on top.
                let value = ts::strip_injected(&tmux_control::unescape_option(&value));
                let slot = match name.as_str() {
                    "fui-wsf" => &mut self.agents.base_formats.0,
                    "fui-wscf" => &mut self.agents.base_formats.1,
                    _ => return,
                };
                if slot.as_deref() != Some(value.as_str()) {
                    *slot = Some(value);
                    self.agents_sync();
                }
            }
            Notice::Exited { generation } => {
                if self.agents.generation != Some(generation) {
                    return;
                }
                tmux_control::forget(generation);
                self.agents.generation = None;
                self.agents.view_in_flight = false;
                self.agents.screen_in_flight = false;
                if !self.should_quit {
                    // `tmux attach -d`, or the attached group session closed:
                    // re-attach wherever forestui's window lives now — at
                    // once after a connection that worked, with growing
                    // backoff after one that died young.
                    let proven = self
                        .agents
                        .connected_at
                        .is_some_and(|at| at.elapsed() >= CONNECTION_PROVEN);
                    let delay = if proven {
                        Duration::ZERO
                    } else {
                        (self.agents.reconnect_delay * 2).clamp(RECONNECT_FIRST, RECONNECT_MAX)
                    };
                    self.agents.reconnect_delay = delay;
                    self.agents.reconnect_at = Some(Instant::now() + delay);
                }
            }
        }
    }

    /// Clear the tick of every session whose window someone is now looking
    /// at. Returns whether anything cleared.
    fn agents_mark_seen(&mut self) -> bool {
        let mut cleared = false;
        let viewed: Vec<String> = self
            .live_sessions
            .values()
            .filter_map(|live| match &live.place {
                LivePlace::Window { window_id, .. } if self.agents.viewed(window_id) => {
                    Some(live.session_id.clone())
                }
                _ => None,
            })
            .collect();
        for session in viewed {
            cleared |= self.agents.tracker.seen(&session);
        }
        cleared
    }

    /// Fold a fresh live scan into the tracker. Called by the scan's fold
    /// after it replaced the map.
    pub(super) fn agents_fold_live(&mut self) {
        let mut changed = false;
        let reports: Vec<(String, crate::agent_status::AgentState, u64, bool)> = self
            .live_sessions
            .values()
            .map(|live| {
                // Somewhere forestui cannot see — another tmux, an editor's
                // terminal — nobody can ever be recorded looking at it, so it
                // never raises a tick that could not be cleared.
                let viewed = match &live.place {
                    LivePlace::Window { window_id, .. } => self.agents.viewed(window_id),
                    LivePlace::Elsewhere { .. } => true,
                };
                (live.session_id.clone(), live.state, live.seq, viewed)
            })
            .collect();
        for (session, state, seq, viewed) in reports {
            if self.agents.tracker.reported(&session) != Some((state, seq)) {
                self.agents
                    .report_times
                    .insert(session.clone(), Instant::now());
            }
            changed |= self.agents.tracker.observe(&session, state, seq, viewed);
        }
        let live = &self.live_sessions;
        self.agents.tracker.retain(|id| live.contains_key(id));
        self.agents
            .report_times
            .retain(|id, _| live.contains_key(id));
        self.agents
            .screen_digests
            .retain(|id, _| live.contains_key(id));
        self.agents_index_owners();
        self.agents_sync();
        if changed {
            self.redraw = true;
        }
        if std::mem::take(&mut self.agents.rescan) {
            self.scan_live_sessions();
        }
    }

    /// The per-tick work: reconnect, notice reports, turn the spinner, read
    /// screens and views when something could change.
    pub(super) fn agents_tick(&mut self) {
        if let Some(at) = self.agents.reconnect_at
            && Instant::now() >= at
        {
            self.agents.reconnect_at = None;
            self.agents_connect();
        }

        // A hook just wrote a heartbeat: the directory's mtime moves on every
        // rename into it. One `stat` a tick is the whole cost of noticing.
        let mtime = std::fs::metadata(crate::services::live::live_dir())
            .and_then(|m| m.modified())
            .ok();
        if mtime.is_some() && mtime != self.agents.live_dir_mtime {
            self.agents.live_dir_mtime = mtime;
            if self.live_scan_in_flight {
                self.agents.rescan = true;
            } else {
                self.scan_live_sessions();
            }
        }

        let now = crate::util::epoch_ms();
        let frame = frame_at(now, speed(self.settings.agent_spinner_ms));
        // A rotating summary moves on once a second whether or not anything
        // works — `!` ⇄ `✓` has no spinner to carry it.
        let slot = rotation_slot(now);
        let mut changed = false;
        if slot != self.agents.slot {
            self.agents.slot = slot;
            changed = self.agents_rotating();
        }
        if frame != self.agents.frame {
            self.agents.frame = frame;
            // A working session's own tmux tab, or its card, animates in
            // every slot, so a frame is due whenever something forestui
            // displays is working.
            changed |= self.agents_spinner_visible();
        }
        if changed {
            self.agents_sync();
            self.redraw = true;
        }

        let due =
            |last: Option<Instant>, every: Duration| last.is_none_or(|t| t.elapsed() >= every);
        if !self.agents.screen_in_flight
            && due(self.agents.last_screen_check, SCREEN_CHECK)
            && tmux_control::connected()
        {
            self.agents_check_screens();
        }
        if self.agents.tracker.watching() && due(self.agents.last_view_poll, VIEW_POLL) {
            self.agents_refresh_view();
        }
        // Keep a live progress state from timing out in the outer terminal.
        if self.agents.progress != (0, 0)
            && self
                .agents
                .progress_sent
                .is_some_and(|t| t.elapsed() >= PROGRESS_REFRESH)
        {
            self.agents_send_progress(self.agents.progress);
        }
    }

    /// The indicators of the live sessions forestui draws somewhere: those in
    /// a window on its tmux (their tab, the outer title) and those a sidebar
    /// row owns (the row, its cards). A session running elsewhere under no
    /// tracked repository shows nowhere.
    fn agents_displayed(&self) -> impl Iterator<Item = Indicator> + '_ {
        self.live_sessions
            .values()
            .filter(|live| {
                matches!(live.place, LivePlace::Window { .. })
                    || self.agents.owners.contains_key(&live.session_id)
            })
            .filter_map(|live| self.agents.tracker.indicator(&live.session_id))
    }

    /// Whether a rotation slot change may show anything new: some summary has
    /// two or more states to rotate through. Every summary covers a subset of
    /// the displayed sessions, so fewer than two distinct states among them
    /// means nothing rotates; two or more may still sit on separate rows, so
    /// this can say yes when nothing moves — a once-a-second repaint at worst.
    pub(super) fn agents_rotating(&self) -> bool {
        Indicator::rotation(self.agents_displayed()).len() > 1
    }

    /// Whether a spinner frame change may show anything new.
    pub(super) fn agents_spinner_visible(&self) -> bool {
        self.agents_displayed()
            .any(|indicator| indicator == Indicator::Working)
    }

    fn agents_check_screens(&mut self) {
        let recent = |session: &str| {
            self.agents
                .report_times
                .get(session)
                .is_some_and(|at| at.elapsed() < RECENT_REPORT)
        };
        let targets: Vec<(String, String)> = self
            .live_sessions
            .values()
            .filter(|live| self.agents.tracker.active(&live.session_id) || recent(&live.session_id))
            .filter_map(|live| match &live.place {
                // The session's own pane, as its heartbeat recorded it — a
                // window's active pane may be a split shell, or another
                // Claude. Only sessions on forestui's tmux: a pane id from
                // another tmux server would name some unrelated pane here.
                LivePlace::Window { window_id, .. } => {
                    let target = if live.pane.is_empty() {
                        window_id.clone()
                    } else {
                        live.pane.clone()
                    };
                    Some((live.session_id.clone(), target))
                }
                LivePlace::Elsewhere { .. } => None,
            })
            .collect();
        if targets.is_empty() {
            return;
        }
        let Some(generation) = self.agents.generation else {
            return;
        };
        self.agents.screen_in_flight = true;
        self.agents.last_screen_check = Some(Instant::now());
        let tx = self.tx.clone();
        tokio::task::spawn_blocking(move || {
            let results = targets
                .into_iter()
                .map(|(session, target)| {
                    let text = tmux_control::run(&["capture-pane", "-p", "-t", &target])
                        .unwrap_or_default();
                    (session, classify(&text), activity_digest(&text))
                })
                .collect();
            tx.send(AppEvent::Agents(AgentEvent::Screens(results, generation)));
        });
    }

    /// The indicator a session shows, and the spinner frame to draw it with —
    /// for forestui's own panes.
    pub fn agent_glyph(&self, session_id: &str) -> Option<(Indicator, &'static str)> {
        let indicator = self.agents.tracker.indicator(session_id)?;
        let spinner = spinner(&self.settings.agent_spinner);
        Some((indicator, indicator.glyph(spinner, self.agents.frame)))
    }

    /// The indicator the sessions that belong to any of `rows` (repository
    /// and worktree ids) show right now — one row, or a collapsed repository
    /// with everything under it. Several different states rotate, in phase
    /// with the outer title.
    pub fn agent_glyph_for_rows(&self, rows: &[uuid::Uuid]) -> Option<(Indicator, &'static str)> {
        let indicators = self
            .agents
            .owners
            .iter()
            .filter(|(_, owner)| rows.contains(owner))
            .filter_map(|(session, _)| self.agents.tracker.indicator(session));
        let indicator = shown(&Indicator::rotation(indicators), self.agents.slot)?;
        let spinner = spinner(&self.settings.agent_spinner);
        Some((indicator, indicator.glyph(spinner, self.agents.frame)))
    }

    /// Map every live session onto the repository or worktree it runs in.
    /// A session is counted for the deepest tracked path containing its
    /// working directory, so a repository does not repeat the states of
    /// worktrees that live inside it.
    pub(super) fn agents_index_owners(&mut self) {
        let mut rows: Vec<(String, uuid::Uuid)> = Vec::new();
        for repo in self.state.repositories() {
            rows.push((resolved(&repo.source_path), repo.id));
            for worktree in &repo.worktrees {
                rows.push((resolved(&worktree.path), worktree.id));
            }
        }
        let paths: Vec<String> = rows.iter().map(|(path, _)| path.clone()).collect();
        self.agents.owners = self
            .live_sessions
            .values()
            .filter_map(|live| {
                let cwd = resolved(&live.cwd);
                let owner = deepest_owner(&cwd, &paths)?;
                let id = rows.iter().find(|(path, _)| path == owner)?.1;
                Some((live.session_id.clone(), id))
            })
            .collect();
    }

    /// What each Claude window on forestui's tmux should show, and every
    /// session's indicator for the outer summary — per session, not per
    /// window, so two states sharing a window both rotate. forestui's own
    /// window is left out of the first: a session in one of its panes still
    /// counts towards the summary, but the tab stays the user's.
    fn agents_desired(&mut self) -> (HashMap<String, Desired>, Vec<Indicator>) {
        let mut desired: HashMap<String, Desired> = HashMap::new();
        let mut everywhere: Vec<Indicator> = Vec::new();
        let own = self.agents.own_window.as_deref();
        for live in self.live_sessions.values() {
            let LivePlace::Window { window_id, .. } = &live.place else {
                continue;
            };
            let indicator = self.agents.tracker.indicator(&live.session_id);
            everywhere.extend(indicator);
            if own == Some(window_id.as_str()) {
                continue;
            }
            let unseen = self
                .agents
                .tracker
                .unseen(&live.session_id)
                .map(|flag| (flag, live.session_id.clone()));
            let want = desired.entry(window_id.clone()).or_default();
            want.0 = Indicator::most_urgent(want.0.into_iter().chain(indicator));
            want.1 = want.1.take().or(unseen);
        }
        // Just-opened windows the scan has not confirmed yet.
        self.agents.pending.retain(|window, opened| {
            !desired.contains_key(window)
                && own != Some(window.as_str())
                && opened.elapsed() < PENDING_GRACE
        });
        for window in self.agents.pending.keys() {
            desired.entry(window.clone()).or_default();
        }
        (desired, everywhere)
    }

    /// Bring tmux in line with the current picture: icons, formats, title
    /// unseen flags, the outer title and the progress ring. Only what
    /// differs from what tmux was last told is sent.
    pub(super) fn agents_sync(&mut self) {
        if !tmux_control::connected() {
            return;
        }
        let spinner = spinner(&self.settings.agent_spinner);
        let frame = self.agents.frame;

        let (desired, everywhere) = self.agents_desired();

        let base = match &self.agents.base_formats {
            (Some(a), Some(b)) => Some((a.clone(), b.clone())),
            _ => None,
        };
        for (window, (indicator, unseen)) in &desired {
            let applied = self.agents.applied.entry(window.clone()).or_default();
            let mut commands: Vec<Vec<String>> = Vec::new();
            if let Some(base) = &base
                && applied.formats.as_ref() != Some(base)
            {
                commands.extend(ts::manage(window, base));
                applied.formats = Some(base.clone());
            }
            let glyph = indicator.map_or("", |i| i.glyph(spinner, frame));
            let icon = ts::icon_value(*indicator, glyph);
            if applied.icon.as_deref() != Some(icon.as_str()) {
                commands.push(ts::set_or_unset(window, ts::ICON, &icon));
                applied.icon = Some(icon);
            }
            let plain = ts::glyph_value(*indicator, glyph);
            if applied.glyph.as_deref() != Some(plain.as_str()) {
                commands.push(ts::set_or_unset(window, ts::GLYPH, &plain));
                applied.glyph = Some(plain);
            }
            let value = unseen.as_ref().map_or(String::new(), |(flag, session)| {
                ts::unseen_value(*flag, session)
            });
            if applied.unseen.as_deref() != Some(value.as_str()) {
                commands.push(ts::set_or_unset(window, ts::UNSEEN, &value));
                applied.unseen = Some(value);
            }
            for command in &commands {
                send(command);
            }
        }
        // Windows that stopped being Claude windows — the session ended, or a
        // crashed run left them formatted — go back to the user's settings.
        let stale: Vec<String> = self
            .agents
            .applied
            .keys()
            .filter(|window| !desired.contains_key(*window))
            .cloned()
            .collect();
        for window in stale {
            self.agents.applied.remove(&window);
            for command in ts::unmanage(&window, false) {
                send(&command);
            }
        }

        // The outer terminal: every state anywhere on this tmux, in turn.
        let rotation = Indicator::rotation(everywhere);
        let slot = self.agents.slot;
        let format = ts::outer_title_format(self.settings.title_hostname);
        if let Some(view) = &self.agents.view {
            for session in &view.group {
                if self.agents.outer_sessions.insert(session.clone()) {
                    send(&strings(&["set-option", "-t", session, "set-titles", "on"]));
                    // A session configured now needs the current format and
                    // prefix too.
                    self.agents.outer_format = None;
                    self.agents.outer_prefix = None;
                }
            }
        }
        if self.agents.outer_format.as_deref() != Some(format.as_str()) {
            for session in &self.agents.outer_sessions {
                send(&strings(&[
                    "set-option",
                    "-t",
                    session,
                    "set-titles-string",
                    &format,
                ]));
            }
            self.agents.outer_format = Some(format);
        }
        let prefix = shown(&rotation, slot)
            .map_or(String::new(), |i| format!("{} ", i.glyph(spinner, frame)));
        if self.agents.outer_prefix.as_deref() != Some(prefix.as_str()) {
            for session in &self.agents.outer_sessions {
                if prefix.is_empty() {
                    send(&strings(&["set-option", "-u", "-t", session, ts::OUTER]));
                } else {
                    send(&strings(&["set-option", "-t", session, ts::OUTER, &prefix]));
                }
            }
            self.agents.outer_prefix = Some(prefix);
        }
        let enabled = self.progress_enabled();
        // The progress ring goes out through forestui's own pane, which is
        // usually not the visible one — `all` lets it through regardless.
        // Switched on whenever the setting says so, mid-run included; left on
        // until exit, where the release clears the ring before closing it.
        if enabled
            && !self.agents.passthrough
            && let Some(pane) = &self.agents.own_pane
        {
            send(&strings(&[
                "set-option",
                "-p",
                "-t",
                pane,
                "allow-passthrough",
                "all",
            ]));
            self.agents.passthrough = true;
        }
        let progress = if enabled {
            ts::progress(ring_shown(&rotation, slot))
        } else {
            (0, 0)
        };
        if progress != self.agents.progress {
            self.agents_send_progress(progress);
        }
    }

    /// Whether to send the outer terminal OSC 9;4 progress. A terminal that
    /// does not know 9;4 can show any OSC 9 as a desktop notification — a
    /// "4;3;0" toast every ten seconds — so "auto" only says yes for the
    /// terminals known to draw it.
    pub(super) fn progress_enabled(&self) -> bool {
        self.settings
            .agent_terminal_progress
            .unwrap_or_else(progress_terminal_detected)
    }

    fn agents_send_progress(&mut self, progress: (u8, u8)) {
        self.agents.progress = progress;
        self.agents.progress_sent = Some(Instant::now());
        self.agents
            .terminal_out
            .push_str(&ts::progress_passthrough(progress));
        // The bytes go out after the next frame; make sure there is one.
        self.redraw = true;
    }

    /// Hand every window, session and pane option back, for a clean exit.
    /// Unseen flags stay: they are how the next run shows a tick the user has
    /// not looked at yet. Waits (briefly) for tmux to acknowledge.
    pub(super) fn agents_release(&mut self) {
        tmux_control::shutting_down();
        if !tmux_control::connected() {
            return;
        }
        for window in self.agents.applied.keys() {
            for command in ts::unmanage(window, true) {
                send(&command);
            }
        }
        for session in &self.agents.outer_sessions {
            for option in ["set-titles", "set-titles-string", ts::OUTER] {
                send(&strings(&["set-option", "-u", "-t", session, option]));
            }
        }
        // Clear the outer progress *before* closing the passthrough it needs.
        if self.agents.progress != (0, 0) {
            use std::io::Write;
            let mut out = std::io::stdout();
            let _ = out.write_all(ts::progress_passthrough((0, 0)).as_bytes());
            let _ = out.flush();
        }
        if self.agents.passthrough
            && let Some(pane) = &self.agents.own_pane
        {
            send(&strings(&[
                "set-option",
                "-pu",
                "-t",
                pane,
                "allow-passthrough",
            ]));
        }
        // Replies come back in order, so an answer to this one means every
        // command above was applied.
        let _ = tmux_control::run_within(&["display-message", "-p", "ok"], Duration::from_secs(1));
        self.agents.applied.clear();
        self.agents.outer_sessions.clear();
        self.agents.outer_format = None;
    }
}

/// Whether forestui was started from a terminal known to draw OSC 9;4
/// (Windows Terminal, Ghostty, ConEmu). Read from the environment the outer
/// terminal handed down; over SSH it usually is not, which is what the
/// Settings switch is for.
fn progress_terminal_detected() -> bool {
    let var = |name: &str| std::env::var(name).unwrap_or_default();
    !var("WT_SESSION").is_empty()
        || !var("ConEmuANSI").is_empty()
        || var("TERM_PROGRAM").eq_ignore_ascii_case("ghostty")
}

/// A digest of what a pane shows *above* Claude's input box — what Claude
/// itself is writing. The box and the status lines below it are left out:
/// the user typing their next prompt is not Claude working.
fn activity_digest(text: &str) -> u64 {
    use std::hash::{Hash, Hasher};
    let above = crate::agent_status::above_input_box(text).unwrap_or(text);
    let mut hasher = std::collections::hash_map::DefaultHasher::new();
    above.hash(&mut hasher);
    hasher.finish()
}

/// A path as the filesystem spells it, so a symlinked forest and the
/// directory Claude reports as its cwd compare equal.
fn resolved(path: &str) -> String {
    if path.is_empty() {
        return String::new();
    }
    crate::state::resolve(path).to_string_lossy().into_owned()
}

fn strings(args: &[&str]) -> Vec<String> {
    args.iter().map(|s| s.to_string()).collect()
}

/// The deepest of `paths` that contains `cwd` — the worktree a session runs
/// in, rather than the repository that happens to hold it.
pub fn deepest_owner<'a>(cwd: &str, paths: &'a [String]) -> Option<&'a str> {
    if cwd.is_empty() {
        return None;
    }
    paths
        .iter()
        .filter(|path| {
            let path = path.trim_end_matches('/');
            !path.is_empty()
                && (cwd == path
                    || cwd
                        .strip_prefix(path)
                        .is_some_and(|rest| rest.starts_with('/')))
        })
        .max_by_key(|path| path.len())
        .map(String::as_str)
}

/// Ask tmux who is looking at what. Blocking; run off the loop.
fn read_view(pane: &str) -> TmuxView {
    let own = tmux_control::run(&[
        "display-message",
        "-p",
        "-t",
        pane,
        "#{session_id}\t#{session_group}",
    ])
    .unwrap_or_default();
    let (own_session, own_group) = own
        .trim_end_matches('\n')
        .split_once('\t')
        .map(|(s, g)| (s.to_string(), g.to_string()))
        .unwrap_or_default();
    let sessions = tmux_control::run(&[
        "list-sessions",
        "-F",
        "#{session_id}\t#{window_id}\t#{session_group}",
    ])
    .unwrap_or_default();
    let clients = tmux_control::run(&[
        "list-clients",
        "-F",
        "#{client_pid}\t#{session_id}\t#{client_flags}",
    ])
    .unwrap_or_default();
    let focus_tracked = tmux_control::run(&["show-options", "-gv", "focus-events"])
        .is_some_and(|v| v.trim() == "on");
    parse_view(
        &own_session,
        &own_group,
        &sessions,
        &clients,
        tmux_control::own_client_pid(),
        focus_tracked,
    )
}

/// Pure form of [`read_view`], for testing.
pub fn parse_view(
    own_session: &str,
    own_group: &str,
    sessions: &str,
    clients: &str,
    own_client_pid: u32,
    focus_tracked: bool,
) -> TmuxView {
    let mut view = TmuxView::default();
    for line in sessions.lines() {
        let parts: Vec<&str> = line.split('\t').collect();
        let [session, window, group] = parts[..] else {
            continue;
        };
        view.active.insert(session.to_string(), window.to_string());
        let ours = if own_group.is_empty() {
            session == own_session
        } else {
            group == own_group
        };
        if ours {
            view.group.push(session.to_string());
        }
    }
    for line in clients.lines() {
        let parts: Vec<&str> = line.split('\t').collect();
        let [pid, session, flags] = parts[..] else {
            continue;
        };
        // forestui's connections are nobody's screen — its own, and another
        // forestui's on the same server (a second forest, a dev build beside
        // the real one). They all attach with `no-output`; iTerm2's
        // `tmux -CC` does not, and has a person behind it.
        let is_own = pid.parse::<u32>().ok() == Some(own_client_pid) && own_client_pid != 0;
        if is_own || flags.split(',').any(|f| f == "no-output") {
            continue;
        }
        // Without focus tracking there is no way to know the terminal lost
        // focus; an attached client counts as looking.
        let focused = !focus_tracked || flags.split(',').any(|f| f == "focused");
        if focused {
            view.watched.insert(session.to_string());
        }
    }
    view
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The tick's two gates: a rotation slot is pushed when the displayed
    /// sessions hold two or more states — spinner or not — and a spinner
    /// frame only when something displayed is working. A session running
    /// elsewhere under no tracked repository shows nowhere and moves neither.
    #[tokio::test]
    async fn the_tick_pushes_slots_and_frames_only_when_they_show() {
        use crate::agent_status::AgentState;
        use crate::services::live::LiveSession;
        let (_dir, mut app) = crate::app::test_support::app_with_fixture();
        let window = |id: &str| LivePlace::Window {
            window_id: id.into(),
            window_name: id.into(),
        };
        let add = |app: &mut App, id: &str, place: LivePlace, states: &[AgentState]| {
            app.live_sessions
                .insert(id.into(), LiveSession::new(id, place));
            for (seq, state) in states.iter().enumerate() {
                app.agents
                    .tracker
                    .observe(id, *state, seq as u64 + 1, false);
            }
        };
        assert!(!app.agents_rotating());
        assert!(!app.agents_spinner_visible());

        // ! alone: steady, nothing animates.
        add(
            &mut app,
            "ask",
            window("@1"),
            &[AgentState::Working, AgentState::Permission],
        );
        assert!(!app.agents_rotating());
        assert!(!app.agents_spinner_visible());

        // ! + ✓ with nothing working still rotates.
        add(
            &mut app,
            "fin",
            window("@2"),
            &[AgentState::Working, AgentState::Done],
        );
        assert!(app.agents_rotating(), "! ⇄ ✓ needs no spinner to move");
        assert!(!app.agents_spinner_visible());

        // Working elsewhere, owned by no row: drawn nowhere.
        add(
            &mut app,
            "far",
            LivePlace::Elsewhere { pid: 1 },
            &[AgentState::Working],
        );
        assert!(!app.agents_spinner_visible(), "nothing shows that spinner");

        // Owned by a row, it shows there.
        let row = app.state.repositories()[0].id;
        app.agents.owners.insert("far".into(), row);
        assert!(app.agents_spinner_visible());
    }

    /// forestui's own window never gets icons, even holding a Claude
    /// session or a just-opened entry: its tab is not an agent's, and its
    /// formats are what the subscriptions read the user's from. The session
    /// still counts towards the outer summary.
    #[tokio::test]
    async fn forestui_own_window_is_never_managed() {
        use crate::agent_status::AgentState;
        use crate::services::live::LiveSession;
        let (_dir, mut app) = crate::app::test_support::app_with_fixture();
        app.agents.own_window = Some("@1".into());
        for (id, window) in [("in-own", "@1"), ("in-tab", "@2")] {
            app.live_sessions.insert(
                id.into(),
                LiveSession::new(
                    id,
                    LivePlace::Window {
                        window_id: window.into(),
                        window_name: window.into(),
                    },
                ),
            );
            app.agents
                .tracker
                .observe(id, AgentState::Working, 1, false);
        }
        app.agents.pending.insert("@1".into(), Instant::now());
        app.agents.pending.insert("@3".into(), Instant::now());

        let (desired, everywhere) = app.agents_desired();
        let mut windows: Vec<&str> = desired.keys().map(String::as_str).collect();
        windows.sort_unstable();
        assert_eq!(windows, ["@2", "@3"]);
        assert_eq!(everywhere.len(), 2, "both sessions feed the summary");
    }

    #[test]
    fn the_view_ignores_its_own_client_and_unfocused_terminals() {
        let view = parse_view(
            "$0",
            "forest",
            "$0\t@1\tforest\n$1\t@4\tforest\n$2\t@9\t\n$3\t@5\t\n",
            "4242\t$0\tattached,focused,control-mode\n\
             100\t$1\tattached,focused,UTF-8\n\
             101\t$2\tattached,UTF-8\n\
             102\t$3\tattached,focused,control-mode\n\
             103\t$4\tattached,focused,control-mode,ignore-size,no-output\n",
            4242,
            true,
        );
        assert!(
            !view.watched.contains("$4"),
            "another forestui's connection is nobody either"
        );
        assert!(
            view.watched.contains("$3"),
            "someone else's control client (iTerm2 -CC) is a person"
        );
        assert_eq!(view.group, vec!["$0".to_string(), "$1".to_string()]);
        assert_eq!(view.active.get("$1").map(String::as_str), Some("@4"));
        assert!(view.watched.contains("$1"));
        assert!(
            !view.watched.contains("$0"),
            "forestui's own client is nobody"
        );
        assert!(
            !view.watched.contains("$2"),
            "an unfocused terminal is away"
        );

        // No focus tracking: attached means looking.
        let view = parse_view(
            "$2",
            "",
            "$2\t@9\t\n",
            "7\t$2\tattached,UTF-8\n",
            4242,
            false,
        );
        assert!(view.watched.contains("$2"));
        assert_eq!(view.group, vec!["$2".to_string()]);
    }

    #[test]
    fn sessions_belong_to_the_deepest_path() {
        let paths = vec![
            "/w/repo".to_string(),
            "/w/repo/.worktrees/feat".to_string(),
            "/w/other/".to_string(),
        ];
        assert_eq!(deepest_owner("/w/repo/src", &paths), Some("/w/repo"));
        assert_eq!(
            deepest_owner("/w/repo/.worktrees/feat", &paths),
            Some("/w/repo/.worktrees/feat")
        );
        assert_eq!(deepest_owner("/w/other/x", &paths), Some("/w/other/"));
        assert_eq!(
            deepest_owner("/w/repository", &paths),
            None,
            "prefix is not a path"
        );
        assert_eq!(deepest_owner("", &paths), None);
    }
}
