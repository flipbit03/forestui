//! The agent status engine: everything between "a hook wrote a word" and "the
//! tab shows a spinner".
//!
//! It is the only place that decides anything. The plugin reports, tmux
//! displays, and this folds both into one picture each time something moves:
//!
//! - **Reports** arrive through the live scan (heartbeat files). The heartbeat
//!   directory is watched (`app/watch.rs`), and a change asks for a scan; only
//!   when that watch is unavailable is the folder `stat`ed on every tick.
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
use std::time::{Duration, Instant};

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
    /// What `@forestui_before`, `_after` and their `_active` twins were
    /// last set to, in [`ts::TabValues::options`] order.
    values: [Option<String>; 4],
    unseen: Option<String>,
}

/// How often a working or waiting session's screen is read.
const SCREEN_CHECK: Duration = Duration::from_secs(1);
/// How often liveness is re-checked (a live scan) while a session forestui
/// displays is working or waiting — **only where exits cannot be watched**
/// (`services/pid_watch.rs`). Everywhere else a Claude's exit is an event,
/// crash and `kill -9` included, and nothing re-checks on a clock.
const LIVENESS_CHECK: Duration = Duration::from_secs(5);
/// The `refresh-client -B` subscription to every pane's foreground command.
const FOREGROUND_SUBSCRIPTION: &str = "fui-fg";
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

/// What one window should show.
#[derive(Debug, Default, Clone, PartialEq)]
struct Desired {
    /// The most urgent indicator of the sessions in it.
    indicator: Option<Indicator>,
    /// The unseen flag to persist, with the session it belongs to.
    unseen: Option<(Indicator, String)>,
    /// Whether a live Claude session runs in it. A tagged window without
    /// one is still managed, idle — but its unseen flag is not this run's
    /// to clear until this run set one.
    live: bool,
}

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
    /// Each pane's foreground command, as the `fui-fg` subscription last
    /// reported it — to tell a change that involves Claude from a build or
    /// a `git` in a terminal tab, which needs no live scan.
    foreground: HashMap<String, String>,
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
    /// A report landed while a scan was already running; scan again after.
    pub(super) rescan: bool,
    /// The heartbeat directory's mtime, for the fallback that only runs while
    /// the folder watch is unavailable.
    live_dir_mtime: Option<std::time::SystemTime>,
    /// Whether forestui's own window was being looked at in the last view,
    /// so a switch back to it can be told from staying on it.
    own_viewed: bool,
    last_screen_check: Option<Instant>,
    /// When liveness was last re-checked; see [`LIVENESS_CHECK`].
    last_liveness_check: Option<Instant>,
    screen_in_flight: bool,
    last_view_poll: Option<Instant>,
    view_in_flight: bool,
    /// Which sidebar rows each live session belongs to, by its working
    /// directory: the deepest repository or worktree holding it, plus every
    /// workspace that contains it (issue #74 D17). Worked out when the live
    /// picture changes, never while drawing — it resolves paths on disk.
    owners: HashMap<String, Vec<uuid::Uuid>>,
    /// The last screen check's digest per session.
    screen_digests: HashMap<String, u64>,
    /// The tag of every window forestui opened on this tmux, by window id:
    /// filled as forestui opens windows and from the seed at every connect,
    /// emptied by reads of the windows that exist (after a close notice, and
    /// after every seed). A tagged window is always managed — its tab
    /// shows the tag whether or not Claude runs in it — so a just-opened
    /// Claude window has its look before the live scan sees Claude start.
    tags: HashMap<String, String>,
    /// When forestui opened each window it tagged this run, so a window read
    /// that was asked for before the window existed cannot drop its tag.
    tagged_at: HashMap<String, Instant>,
    /// A read of the existing windows is under way; another close notice
    /// arrived meanwhile and asks for one more.
    windows_in_flight: bool,
    windows_recheck: bool,
    /// Windows a close notice named, and when, until a read says whether
    /// they are gone. Left alone meanwhile: a closed window would only be
    /// sent options it can no longer take.
    closing: HashMap<String, Instant>,
}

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
        // The tags are kept — clearing them would draw every live tab
        // untagged until the seed answers — but none is trusted until the
        // window read that follows the seed: a window that closed while
        // forestui was not connected sent no notice, and must not be sent
        // anything either. A read the old connection had in flight will be
        // dropped, so it no longer counts.
        let now = Instant::now();
        agents.closing = agents.tags.keys().map(|w| (w.clone(), now)).collect();
        agents.windows_in_flight = false;
        agents.windows_recheck = false;
        agents.outer_sessions.clear();
        // The subscription resends every pane's value on a new connection.
        agents.foreground.clear();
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
        // Every pane's foreground command, pushed when it changes: Ctrl-Z, a
        // `fg`, an exit to the shell and an up-arrow restart all change it
        // in a Claude window, and none of them writes a file or ends the
        // process — a stop is not an exit. Each change is a live scan.
        tmux_control::send(&[
            "refresh-client",
            "-B",
            &format!("{FOREGROUND_SUBSCRIPTION}:%*:#{{pane_current_command}}"),
        ]);
        self.agents_seed(&pane, generation);
        self.agents_refresh_view();
        self.request_live_scan();
    }

    /// A window forestui just opened, with the tag it was stamped with:
    /// managed right away, so its tab shows the tag from its first frame.
    pub(super) fn agents_track_window(&mut self, window_id: &str, tag: &str) {
        self.agents
            .tags
            .insert(window_id.to_string(), tag.to_string());
        self.agents
            .tagged_at
            .insert(window_id.to_string(), Instant::now());
        self.agents_sync();
        self.request_live_scan();
    }

    /// Read what a previous run left on this session's windows.
    fn agents_seed(&self, pane: &str, generation: u64) {
        let tx = self.tx.clone();
        let pane = pane.to_string();
        tokio::task::spawn_blocking(move || {
            let format = format!(
                "#{{window_id}}\t#{{{}}}\t#{{{}}}\t#{{{}}}\t#{{@claude_session_id}}",
                ts::MANAGED,
                ts::TAG,
                ts::UNSEEN
            );
            let out = tmux_control::run(&["list-windows", "-t", &pane, "-F", &format])
                .unwrap_or_default();
            let mut managed = Vec::new();
            let mut tags = Vec::new();
            let mut unseen = Vec::new();
            for line in out.lines() {
                let parts: Vec<&str> = line.split('\t').collect();
                let [window, is_managed, tag, flag, session] = parts[..] else {
                    continue;
                };
                if !is_managed.is_empty() {
                    managed.push(window.to_string());
                }
                if !tag.is_empty() {
                    tags.push((window.to_string(), tmux_control::unescape_option(tag)));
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
                tags,
                unseen,
                generation,
            }));
        });
    }

    /// Re-read which windows exist, off the loop, to drop the tags of the
    /// ones that closed.
    fn agents_check_windows(&mut self) {
        if self.agents.windows_in_flight {
            self.agents.windows_recheck = true;
            return;
        }
        let (Some(pane), Some(generation)) = (self.agents.own_pane.clone(), self.agents.generation)
        else {
            return;
        };
        self.agents.windows_in_flight = true;
        let tx = self.tx.clone();
        tokio::task::spawn_blocking(move || {
            let asked = Instant::now();
            let existing = tmux_control::run(&["list-windows", "-t", &pane, "-F", "#{window_id}"])
                .map(|out| out.lines().map(|l| l.trim().to_string()).collect());
            tx.send(AppEvent::Agents(AgentEvent::Windows {
                existing,
                asked,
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
            | AgentEvent::Windows { generation, .. }
            | AgentEvent::Screens(_, generation)
                if self.agents.generation != Some(generation) => {}
            AgentEvent::Windows {
                existing, asked, ..
            } => {
                self.agents.windows_in_flight = false;
                // A failed read settles nothing about which windows exist;
                // the windows it was asked about are taken as alive rather
                // than left frozen until some later notice.
                if existing.is_none() {
                    self.agents.closing.retain(|_, noticed| *noticed > asked);
                }
                if let Some(existing) = existing {
                    let agents = &mut self.agents;
                    let tagged_at = &agents.tagged_at;
                    agents.tags.retain(|window, _| {
                        existing.contains(window)
                            || tagged_at.get(window).is_some_and(|at| *at > asked)
                    });
                    // Gone windows are forgotten without a word to tmux,
                    // which discarded their options with them.
                    agents.applied.retain(|window, _| existing.contains(window));
                    // Settled by this read, unless the notice came after it
                    // was asked for — the recheck below answers those.
                    agents.closing.retain(|_, noticed| *noticed > asked);
                }
                let tags = &self.agents.tags;
                self.agents
                    .tagged_at
                    .retain(|window, _| tags.contains_key(window));
                if std::mem::take(&mut self.agents.windows_recheck) {
                    self.agents_check_windows();
                }
                self.agents_sync();
            }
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
                // Someone switched back to forestui's own window: the focus
                // return that terminal focus events report, seen from tmux —
                // the only signal under `--no-focus-events` (issue #74 D19).
                let own_viewed = self
                    .agents
                    .own_window
                    .as_deref()
                    .is_some_and(|own| self.agents.viewed(own));
                if std::mem::replace(&mut self.agents.own_viewed, own_viewed) != own_viewed
                    && own_viewed
                {
                    self.reconcile_on_return();
                }
            }
            AgentEvent::Seed {
                managed,
                tags,
                unseen,
                ..
            } => {
                // Windows an earlier run left formatted are adopted as managed
                // with nothing known applied: the next sync re-applies them
                // (tagged, or still a Claude window) or hands them back.
                for window in managed {
                    self.agents.applied.entry(window).or_default();
                }
                // Merged, not replaced: a window opened since the connect
                // may not have been listed yet. A window that closed between
                // the seed's read and now is caught by the read below.
                self.agents.tags.extend(tags);
                for (session, flag) in unseen {
                    self.agents.tracker.seed_unseen(&session, flag);
                }
                self.agents_check_windows();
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
                self.agents.closing.insert(window, Instant::now());
                // But a close notice does not always mean the window is gone:
                // tmux sends one for every window of a grouped session that
                // closes, though each lives on in the rest of the group. The
                // tag is forestui's only record of what the window is, so it
                // goes only once a read shows the window really closed.
                self.agents_check_windows();
                // Queued, not dropped, behind a scan already running: that
                // one may have listed the windows before this close, and no
                // timer would ever correct it.
                self.request_live_scan();
            }
            Notice::WindowsChanged => self.request_live_scan(),
            Notice::ClientsChanged => self.agents_refresh_view(),
            Notice::Subscription { name, pane, value } => {
                if name == FOREGROUND_SUBSCRIPTION {
                    // Only a change to or from Claude moves anything: an exit
                    // to the shell, a Ctrl-Z, a `fg`, an up-arrow restart.
                    let previous = self.agents.foreground.insert(pane, value.clone());
                    let claude = |command: &str| {
                        crate::services::live::looks_like_claude(command.trim(), "")
                    };
                    if claude(&value) || previous.as_deref().is_some_and(claude) {
                        self.request_live_scan();
                    }
                    return;
                }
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
                // A stopped process does nothing, whatever it last reported:
                // no spinner on its tab, and no screen check reading the
                // shell prompt in its pane as a finished turn. `fg` reports
                // its state again.
                let state = if live.suspended {
                    crate::agent_status::AgentState::Idle
                } else {
                    live.state
                };
                (live.session_id.clone(), state, live.seq, viewed)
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

        // Heartbeats are noticed by the folder watch (`app/watch.rs`). Only
        // when that watch is unavailable does the engine fall back to one
        // `stat` a tick: the directory's mtime moves on every rename into it.
        if !self.live_dir_watched() {
            let mtime = std::fs::metadata(crate::services::live::live_dir())
                .and_then(|m| m.modified())
                .ok();
            if mtime.is_some() && mtime != self.agents.live_dir_mtime {
                self.agents.live_dir_mtime = mtime;
                self.request_live_scan();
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
        // Where exits cannot be watched, a crash while something displayed
        // is working or waiting would go unnoticed: nothing on disk changes.
        // Re-check liveness, slowly.
        if self.exits_unwatched
            && due(self.agents.last_liveness_check, LIVENESS_CHECK)
            && self.agents_any_active()
        {
            self.agents.last_liveness_check = Some(Instant::now());
            self.request_live_scan();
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

    /// Whether any live session forestui displays is working or waiting.
    fn agents_any_active(&self) -> bool {
        self.live_sessions.values().any(|live| {
            self.agents.tracker.active(&live.session_id)
                && (matches!(live.place, LivePlace::Window { .. })
                    || self.agents.owners.contains_key(&live.session_id))
        })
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
            // A stopped Claude's pane shows its last frame (a spinner line
            // included) above a shell prompt: reading it would make work of
            // what is a pause.
            .filter(|live| !live.suspended)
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
            .filter(|(_, owners)| owners.iter().any(|owner| rows.contains(owner)))
            .filter_map(|(session, _)| self.agents.tracker.indicator(session));
        let indicator = shown(&Indicator::rotation(indicators), self.agents.slot)?;
        let spinner = spinner(&self.settings.agent_spinner);
        Some((indicator, indicator.glyph(spinner, self.agents.frame)))
    }

    /// Map every live session onto the rows it belongs to. A session is
    /// counted for the deepest tracked repository or worktree containing its
    /// working directory, so a repository does not repeat the states of
    /// worktrees that live inside it — and, apart from that, for every
    /// visible workspace that contains it (issue #74 D17): a workspace is the
    /// "everything inside" view, so it shows a session a repository inside
    /// it shows too.
    pub(super) fn agents_index_owners(&mut self) {
        // Each row's path and id, and the workspace whose tree it belongs to
        // (issue #74 R7): a repository inside a workspace, and its worktrees
        // — which live outside the workspace's folder — count for it too.
        let mut rows: Vec<(String, uuid::Uuid, Option<uuid::Uuid>)> = Vec::new();
        for repo in self.state.repositories() {
            let workspace = self
                .state
                .workspace_of(repo)
                .filter(|w| !self.state.hidden_workspaces.contains(&w.id))
                .map(|w| w.id);
            rows.push((resolved(&repo.source_path), repo.id, workspace));
            for worktree in &repo.worktrees {
                rows.push((resolved(&worktree.path), worktree.id, workspace));
            }
        }
        let paths: Vec<String> = rows.iter().map(|(path, _, _)| path.clone()).collect();
        let workspaces: Vec<(String, uuid::Uuid)> = self
            .state
            .visible_workspaces()
            .map(|w| (resolved(&w.path), w.id))
            .collect();
        self.agents.owners = self
            .live_sessions
            .values()
            .filter_map(|live| {
                let cwd = resolved(&live.cwd);
                let row = deepest_owner(&cwd, &paths)
                    .and_then(|owner| rows.iter().find(|(path, _, _)| path == owner));
                let mut owners: Vec<uuid::Uuid> = row.map(|(_, id, _)| *id).into_iter().collect();
                owners.extend(
                    workspaces
                        .iter()
                        .filter(|(root, _)| crate::services::claude_session::is_within(&cwd, root))
                        .map(|(_, id)| *id),
                );
                if let Some((_, _, Some(workspace))) = row
                    && !owners.contains(workspace)
                {
                    owners.push(*workspace);
                }
                (!owners.is_empty()).then(|| (live.session_id.clone(), owners))
            })
            .collect();
    }

    /// The rows a live session belongs to, for tests.
    #[cfg(test)]
    pub(super) fn agents_owners_of(&self, session_id: &str) -> Vec<uuid::Uuid> {
        self.agents
            .owners
            .get(session_id)
            .cloned()
            .unwrap_or_default()
    }

    /// What each managed window on forestui's tmux should show — the
    /// windows forestui opened (tagged) and any other window with a live
    /// Claude session — and every session's indicator for the outer summary:
    /// per session, not per window, so two states sharing a window both
    /// rotate. forestui's own window is left out of the first: a session in
    /// one of its panes still counts towards the summary, but the tab stays
    /// the user's.
    fn agents_desired(&self) -> (HashMap<String, Desired>, Vec<Indicator>) {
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
            want.indicator = Indicator::most_urgent(want.indicator.into_iter().chain(indicator));
            want.unseen = want.unseen.take().or(unseen);
            want.live = true;
        }
        for window in self.agents.tags.keys() {
            if own != Some(window.as_str()) {
                desired.entry(window.clone()).or_default();
            }
        }
        // Until a read says whether a window named by a close notice is gone,
        // nothing is sent to it.
        desired.retain(|window, _| !self.agents.closing.contains_key(window));
        (desired, everywhere)
    }

    /// What the windows need sent to match the current picture — formats,
    /// tab values, unseen flags, and hand-backs for windows no longer
    /// managed — recorded as sent; and every session's indicator, for the
    /// outer summary.
    fn agents_window_commands(&mut self) -> (Vec<Vec<String>>, Vec<Indicator>) {
        let spinner = spinner(&self.settings.agent_spinner);
        let frame = self.agents.frame;
        let look = ts::TabLook::from_settings(&self.settings);
        let (desired, everywhere) = self.agents_desired();
        let base = match &self.agents.base_formats {
            (Some(a), Some(b)) => Some((a.clone(), b.clone())),
            _ => None,
        };
        let mut commands: Vec<Vec<String>> = Vec::new();
        for (window, want) in &desired {
            let tag = self.agents.tags.get(window).map(String::as_str);
            let applied = self.agents.applied.entry(window.clone()).or_default();
            if let Some(base) = &base
                && applied.formats.as_ref() != Some(base)
            {
                commands.extend(ts::manage(window, base));
                applied.formats = Some(base.clone());
            }
            let icon = want.indicator.map(|i| (i, i.glyph(spinner, frame)));
            let values = ts::tab_values(&look, tag, icon);
            commands.extend(apply_values(window, &mut applied.values, &values));
            // A window with no live session leaves a flag it may have from
            // an earlier run alone — clearing it before the live scan has
            // run would lose a tick the user has not seen — and clears only
            // one this run set.
            if want.live || applied.unseen.as_ref().is_some_and(|v| !v.is_empty()) {
                let value = want
                    .unseen
                    .as_ref()
                    .map_or(String::new(), |(flag, session)| {
                        ts::unseen_value(*flag, session)
                    });
                if applied.unseen.as_deref() != Some(value.as_str()) {
                    commands.push(ts::set_or_unset(window, ts::UNSEEN, &value));
                    applied.unseen = Some(value);
                }
            }
        }
        // Untagged windows whose Claude session ended, or that an earlier
        // run left formatted, go back to the user's settings. A window still
        // waiting on a read is neither: it may be gone, and is sent nothing.
        let stale: Vec<String> = self
            .agents
            .applied
            .keys()
            .filter(|window| {
                !desired.contains_key(*window) && !self.agents.closing.contains_key(*window)
            })
            .cloned()
            .collect();
        for window in stale {
            self.agents.applied.remove(&window);
            commands.extend(ts::unmanage(&window, false));
        }
        (commands, everywhere)
    }

    /// Bring tmux in line with the current picture: icons, formats, title
    /// unseen flags, the outer title and the progress ring. Only what
    /// differs from what tmux was last told is sent.
    pub(super) fn agents_sync(&mut self) {
        if !tmux_control::connected() {
            return;
        }
        let (commands, everywhere) = self.agents_window_commands();
        for command in &commands {
            send(command);
        }
        let spinner = spinner(&self.settings.agent_spinner);
        let frame = self.agents.frame;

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
        let prefix = ts::outer_prefix(shown(&rotation, slot).map(|i| i.glyph(spinner, frame)));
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

    /// What exit sends for the windows: tagged windows back to their idle
    /// look, every other window handed back.
    fn agents_release_commands(&mut self) -> Vec<Vec<String>> {
        let look = ts::TabLook::from_settings(&self.settings);
        let mut commands = Vec::new();
        for (window, applied) in &mut self.agents.applied {
            match self.agents.tags.get(window) {
                Some(tag) => {
                    let idle = ts::tab_values(&look, Some(tag), None);
                    commands.extend(apply_values(window, &mut applied.values, &idle));
                }
                None => commands.extend(ts::unmanage(window, true)),
            }
        }
        // A window still waiting on a read has no `applied` entry, but may
        // still show an icon: a tagged one gets its idle look, any other is
        // handed back, as above. If it is gone, tmux refuses the commands and
        // nothing is lost.
        for window in self.agents.closing.keys() {
            if self.agents.applied.contains_key(window) {
                continue;
            }
            match self.agents.tags.get(window) {
                Some(tag) => {
                    let idle = ts::tab_values(&look, Some(tag), None);
                    for (option, value) in idle.options() {
                        commands.push(ts::set_or_unset(window, option, value));
                    }
                }
                None => commands.extend(ts::unmanage(window, true)),
            }
        }
        commands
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

    /// Hand every window, session and pane option back, for a clean exit —
    /// except what the windows forestui opened need to keep their look:
    /// their tags, formats and separators stay, and only the live icons go,
    /// so the tabs do not drop to identical bare names while forestui is
    /// closed. The next run adopts them. Unseen flags stay too: they are how
    /// the next run shows a tick the user has not looked at yet. Waits
    /// (briefly) for tmux to acknowledge.
    pub(super) fn agents_release(&mut self) {
        tmux_control::shutting_down();
        if !tmux_control::connected() {
            return;
        }
        for command in self.agents_release_commands() {
            send(&command);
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

/// The commands that bring a window's four tab values from `applied` to
/// `values`, recording what was sent.
fn apply_values(
    window: &str,
    applied: &mut [Option<String>; 4],
    values: &ts::TabValues,
) -> Vec<Vec<String>> {
    let mut commands = Vec::new();
    for (slot, (option, value)) in applied.iter_mut().zip(values.options()) {
        if slot.as_deref() != Some(value) {
            commands.push(ts::set_or_unset(window, option, value));
            *slot = Some(value.to_string());
        }
    }
    commands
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
        app.agents.owners.insert("far".into(), vec![row]);
        assert!(app.agents_spinner_visible());
    }

    /// forestui's own window never gets icons, even holding a Claude
    /// session or a tag: its tab is not an agent's, and its formats are what
    /// the subscriptions read the user's from. The session still counts
    /// towards the outer summary.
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
        app.agents.tags.insert("@1".into(), "claude".into());
        app.agents.tags.insert("@3".into(), "edit".into());

        let (desired, everywhere) = app.agents_desired();
        let mut windows: Vec<&str> = desired.keys().map(String::as_str).collect();
        windows.sort_unstable();
        assert_eq!(windows, ["@2", "@3"]);
        assert_eq!(everywhere.len(), 2, "both sessions feed the summary");
    }

    /// An app with the user's formats known, a tagged editor window `@5`, a
    /// tagged Claude window `@6` working, and an untagged window `@7` with a
    /// Claude the user started by hand, also working.
    fn engine() -> (tempfile::TempDir, App) {
        use crate::agent_status::AgentState;
        use crate::services::live::LiveSession;
        let (dir, mut app) = crate::app::test_support::app_with_fixture();
        app.agents.base_formats = (Some(" #I:#W ".into()), Some(" #I:#W* ".into()));
        app.agents.tags.insert("@5".into(), "edit".into());
        app.agents.tags.insert("@6".into(), "yolo".into());
        for (id, window) in [("tagged", "@6"), ("by-hand", "@7")] {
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
        (dir, app)
    }

    /// The commands that set `option` on `window`, among `commands`.
    fn sets<'a>(commands: &'a [Vec<String>], window: &str, option: &str) -> Vec<&'a Vec<String>> {
        commands
            .iter()
            .filter(|c| c.get(3).map(String::as_str) == Some(window))
            .filter(|c| c.get(4).map(String::as_str) == Some(option))
            .collect()
    }

    /// A tagged window is managed with or without a live Claude: idle, it
    /// shows its tag and separator. An untagged window is managed only
    /// while its Claude lives, and handed back when it leaves.
    #[tokio::test]
    async fn tagged_windows_stay_managed_and_untagged_ones_follow_claude() {
        let (_dir, mut app) = engine();
        let (commands, _) = app.agents_window_commands();
        let look = ts::TabLook::default();
        let idle_edit = ts::tab_values(&look, Some("edit"), None);
        assert_eq!(
            sets(&commands, "@5", ts::BEFORE),
            [&ts::set_window("@5", ts::BEFORE, &idle_edit.before)]
        );
        assert!(
            sets(&commands, "@5", "window-status-format")
                .iter()
                .any(|c| c[5].contains("#{@forestui_before}#W#{@forestui_after}")),
            "the idle tagged window gets the formats"
        );
        let glyph =
            Indicator::Working.glyph(spinner(&app.settings.agent_spinner), app.agents.frame);
        let busy = ts::tab_values(&look, Some("yolo"), Some((Indicator::Working, glyph)));
        assert_eq!(
            sets(&commands, "@6", ts::BEFORE),
            [&ts::set_window("@6", ts::BEFORE, &busy.before)]
        );
        let by_hand = ts::tab_values(&look, None, Some((Indicator::Working, glyph)));
        assert_eq!(
            sets(&commands, "@7", ts::BEFORE_ACTIVE),
            [&ts::set_window(
                "@7",
                ts::BEFORE_ACTIVE,
                &by_hand.before_active
            )]
        );
        assert!(
            sets(&commands, "@5", ts::UNSEEN).is_empty(),
            "a window with no live session leaves a flag an earlier run left"
        );

        // Both Claudes leave.
        app.live_sessions.clear();
        let (commands, _) = app.agents_window_commands();
        assert!(
            commands.contains(&ts::unset_window("@7", "window-status-format")),
            "the untagged window is handed back"
        );
        assert!(
            !commands.contains(&ts::unset_window("@6", "window-status-format")),
            "the tagged one is not"
        );
        let idle_yolo = ts::tab_values(&look, Some("yolo"), None);
        assert_eq!(
            sets(&commands, "@6", ts::BEFORE),
            [&ts::set_window("@6", ts::BEFORE, &idle_yolo.before)]
        );
        assert!(app.agents.applied.contains_key("@5"));
        assert!(app.agents.applied.contains_key("@6"));
        assert!(!app.agents.applied.contains_key("@7"));
    }

    /// A close notice alone keeps the tag — tmux sends one for every window
    /// of a grouped session that closes, though they all live on — and the
    /// read that follows drops only windows that are really gone, never one
    /// forestui opened after the read was asked for.
    #[tokio::test]
    async fn only_a_window_that_is_gone_loses_its_tag() {
        let (_dir, mut app) = engine();
        app.agents.generation = Some(1);
        app.agents_notice(Notice::WindowClosed {
            window: "@5".into(),
        });
        assert!(app.agents.tags.contains_key("@5"), "a notice is not proof");

        let asked = Instant::now();
        app.agents.tags.insert("@8".into(), "term".into());
        app.agents
            .tagged_at
            .insert("@8".into(), asked + Duration::from_millis(5));
        app.agents_event(AgentEvent::Windows {
            existing: Some(["@6".to_string()].into_iter().collect()),
            asked,
            generation: 1,
        });
        let mut left: Vec<&str> = app.agents.tags.keys().map(String::as_str).collect();
        left.sort_unstable();
        assert_eq!(left, ["@6", "@8"]);

        // A read from an older connection, or one that failed, drops nothing.
        for (existing, generation) in [(Some(HashSet::new()), 7), (None, 1)] {
            app.agents_event(AgentEvent::Windows {
                existing,
                asked: Instant::now(),
                generation,
            });
            assert_eq!(app.agents.tags.len(), 2);
        }
    }

    /// The foreground-command subscription asks for a live scan only when
    /// a pane's command moves to or from Claude — a Ctrl-Z, a `fg`, an exit,
    /// a restart — never for a build or a `git` in a terminal tab.
    #[tokio::test]
    async fn only_a_change_involving_claude_rescans() {
        let (_dir, mut app) = engine();
        let fg = |pane: &str, value: &str| Notice::Subscription {
            name: FOREGROUND_SUBSCRIPTION.into(),
            pane: pane.into(),
            value: value.into(),
        };
        for (pane, value, scans) in [
            ("%1", "zsh", false),
            ("%1", "cargo", false),
            ("%1", "zsh", false),
            ("%2", "2.1.353", true), // a Claude appears
            ("%2", "zsh", true),     // and exits, or is suspended
            ("%2", "zsh", false),
            ("%2", "claude", true), // restarted
        ] {
            app.live_scan_in_flight_for_test(false);
            app.agents_notice(fg(pane, value));
            assert_eq!(
                app.live_scan_in_flight_for_test(false),
                scans,
                "{pane} {value}"
            );
        }
    }

    /// A Settings change is a sync away from every tab: exactly the values
    /// that differ are re-sent, nothing else.
    #[tokio::test]
    async fn a_tab_setting_resends_only_what_changed() {
        let (_dir, mut app) = engine();
        app.live_sessions.clear();
        let _ = app.agents_window_commands();
        let (again, _) = app.agents_window_commands();
        assert!(again.is_empty(), "nothing changed, nothing sent: {again:?}");

        // A new separator colour changes the inactive tabs' "before" only.
        app.settings.tab_separator_colour = "colour140".into();
        let (commands, _) = app.agents_window_commands();
        let mut options: Vec<(&str, &str)> = commands
            .iter()
            .map(|c| (c[3].as_str(), c[4].as_str()))
            .collect();
        options.sort_unstable();
        assert_eq!(options, [("@5", ts::BEFORE), ("@6", ts::BEFORE)]);
        assert!(commands[0][5].contains("fg=colour140"));

        // The end position moves nothing on idle tabs: no icon to move.
        app.settings.tab_icon_position = "end".into();
        let (commands, _) = app.agents_window_commands();
        assert!(commands.is_empty(), "{commands:?}");

        // A new separator reaches both variants of "before".
        app.settings.tab_separator = "┃".into();
        let (commands, _) = app.agents_window_commands();
        assert_eq!(commands.len(), 4);
        assert!(commands.iter().all(|c| c[5].contains('┃')));
    }

    /// Exit leaves the windows forestui opened their look — formats, tag,
    /// separator, the managed marker — at their idle values, and hands every
    /// other window back.
    #[tokio::test]
    async fn exit_keeps_tags_and_clears_only_icons() {
        let (_dir, mut app) = engine();
        let _ = app.agents_window_commands();
        let commands = app.agents_release_commands();
        let look = ts::TabLook::default();
        let idle_yolo = ts::tab_values(&look, Some("yolo"), None);
        assert_eq!(
            sets(&commands, "@6", ts::BEFORE),
            [&ts::set_window("@6", ts::BEFORE, &idle_yolo.before)],
            "the working icon goes, the tag stays"
        );
        assert!(
            sets(&commands, "@5", ts::BEFORE).is_empty(),
            "an idle tagged window is already as it should be left"
        );
        for window in ["@5", "@6"] {
            for option in [
                "window-status-format",
                "window-status-current-format",
                ts::TAG,
                ts::KIND,
                ts::PATH,
                ts::MANAGED,
                ts::UNSEEN,
            ] {
                assert!(
                    !commands.contains(&ts::unset_window(window, option)),
                    "{window} loses {option}"
                );
            }
        }
        for option in ["window-status-format", ts::BEFORE, ts::MANAGED] {
            assert!(
                commands.contains(&ts::unset_window("@7", option)),
                "the hand-started Claude's window keeps {option}"
            );
        }
        assert!(!commands.contains(&ts::unset_window("@7", ts::UNSEEN)));
    }

    /// A window named by a close notice is sent nothing until a read says
    /// whether it is gone; gone, it is forgotten without a single command —
    /// tmux took its options with it — and alive (a grouped session's close),
    /// it is formatted again.
    #[tokio::test]
    async fn a_closing_window_is_sent_nothing() {
        let (_dir, mut app) = engine();
        app.agents.generation = Some(1);
        let _ = app.agents_window_commands();
        for window in ["@5", "@6"] {
            app.agents_notice(Notice::WindowClosed {
                window: window.into(),
            });
        }
        app.settings.tab_separator = "┃".into();
        let (commands, _) = app.agents_window_commands();
        assert!(
            commands.iter().all(|c| c[3] != "@5" && c[3] != "@6"),
            "{commands:?}"
        );

        // @5 is gone, @6 lives on in the rest of its group.
        app.agents_event(AgentEvent::Windows {
            existing: Some(["@6".to_string(), "@7".to_string()].into_iter().collect()),
            asked: Instant::now(),
            generation: 1,
        });
        assert!(!app.agents.tags.contains_key("@5"));
        assert!(!app.agents.applied.contains_key("@5"));
        assert!(app.agents.closing.is_empty());
        let (commands, _) = app.agents_window_commands();
        assert!(commands.iter().all(|c| c[3] != "@5"), "{commands:?}");
        assert!(
            commands
                .iter()
                .any(|c| c[3] == "@6" && c[4] == "window-status-format"),
            "the window that lives on is formatted again: {commands:?}"
        );
    }

    /// After a reconnect nothing is sent to a tagged window until the read
    /// that follows the seed says it still exists — not even the hand-back a
    /// window adopted from the seed would otherwise get — and a failed read
    /// lets the windows go on rather than freezing them.
    #[tokio::test]
    async fn after_a_reconnect_windows_wait_for_the_read() {
        let (_dir, mut app) = engine();
        app.agents.generation = Some(1);
        let now = Instant::now();
        app.agents.closing = app.agents.tags.keys().map(|w| (w.clone(), now)).collect();
        app.agents_event(AgentEvent::Seed {
            managed: vec!["@5".into(), "@6".into()],
            tags: vec![("@5".into(), "edit".into()), ("@6".into(), "yolo".into())],
            unseen: vec![],
            generation: 1,
        });
        let (commands, _) = app.agents_window_commands();
        assert!(
            commands.iter().all(|c| c[3] != "@5" && c[3] != "@6"),
            "{commands:?}"
        );
        app.agents_event(AgentEvent::Windows {
            existing: None,
            asked: Instant::now(),
            generation: 1,
        });
        assert!(app.agents.closing.is_empty());
        let (commands, _) = app.agents_window_commands();
        assert!(commands.iter().any(|c| c[3] == "@5"), "{commands:?}");
        assert!(
            !commands.contains(&ts::unset_window("@5", "window-status-format")),
            "{commands:?}"
        );
    }

    /// A read an older connection asked for changes nothing: not the tags,
    /// and not the in-flight flag of the current connection's own read.
    #[tokio::test]
    async fn a_stale_read_changes_nothing() {
        let (_dir, mut app) = engine();
        app.agents.generation = Some(2);
        app.agents.windows_in_flight = true;
        app.agents_event(AgentEvent::Windows {
            existing: Some(HashSet::new()),
            asked: Instant::now(),
            generation: 1,
        });
        assert!(app.agents.windows_in_flight);
        assert_eq!(app.agents.tags.len(), 2);
    }

    /// Exit returns a tagged window still waiting on a read to its idle look
    /// as well, so a spinner it showed cannot stay frozen on it.
    #[tokio::test]
    async fn exit_idles_windows_still_waiting_on_a_read() {
        let (_dir, mut app) = engine();
        let _ = app.agents_window_commands();
        for window in ["@6", "@7"] {
            app.agents_notice(Notice::WindowClosed {
                window: window.into(),
            });
        }
        let commands = app.agents_release_commands();
        let idle = ts::tab_values(&ts::TabLook::default(), Some("yolo"), None);
        assert!(
            commands.contains(&ts::set_window("@6", ts::BEFORE, &idle.before)),
            "{commands:?}"
        );
        assert!(
            commands.contains(&ts::unset_window("@7", "window-status-format")),
            "an untagged window is handed back: {commands:?}"
        );
    }

    /// The seed adopts what an earlier run left: tags are merged into what
    /// this run already knows, so a window opened since the connect stays.
    #[tokio::test]
    async fn the_seed_merges_tags() {
        let (_dir, mut app) = crate::app::test_support::app_with_fixture();
        app.agents.generation = Some(3);
        app.agents.tags.insert("@9".into(), "term".into());
        app.agents_event(AgentEvent::Seed {
            managed: vec!["@4".into()],
            tags: vec![("@4".into(), "opus".into())],
            unseen: vec![],
            generation: 3,
        });
        assert_eq!(app.agents.tags.get("@4").map(String::as_str), Some("opus"));
        assert_eq!(app.agents.tags.get("@9").map(String::as_str), Some("term"));
        assert!(app.agents.applied.contains_key("@4"));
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
