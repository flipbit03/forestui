//! The sessions on screen and the live map: scans, the per-card refresh, pins,
//! and the exit watch on every running Claude.

use super::{App, DetailItem, SESSION_LIMIT, detail};
use crate::event::{AppEvent, Severity};
use crate::models::ClaudeSession;
use crate::services::claude_session::{self, SessionScope};
use crate::services::live::LiveSession;
use std::collections::{HashMap, HashSet};
use std::time::Instant;

/// Where every Claude session runs, and the watch on each one's exit.
#[derive(Debug, Default)]
pub struct Live {
    /// Where each Claude session is running, from the last live scan — a
    /// stamped tmux window or, via the plugin's heartbeat, anywhere else on
    /// the machine. A card whose id is here has a running Claude somewhere.
    pub sessions: HashMap<String, LiveSession>,
    exit_watches: ExitWatches,
    /// Exits cannot be watched here: the agent engine re-checks liveness on
    /// a clock instead (`LIVENESS_CHECK`).
    pub(super) exits_unwatched: bool,
    /// When the legacy-tmux liveness check last ran; see `LEGACY_LIVE_SCAN`.
    pub(super) last_legacy_scan: Option<Instant>,
}

/// One exit watch per live claude process (`services/pid_watch.rs`): its exit
/// — a crash and `kill -9` included — is a live scan at once. Each carries the
/// watch's own number, so a late exit of a watch that was replaced (a reused
/// pid) cannot drop its successor.
#[derive(Debug, Default)]
struct ExitWatches {
    by_pid: HashMap<u32, (u64, tokio::task::AbortHandle)>,
    last: u64,
}

impl ExitWatches {
    fn has(&self, pid: u32) -> bool {
        self.by_pid.contains_key(&pid)
    }

    /// Start a watch; `start` gets the number its exit event must carry.
    fn add(&mut self, pid: u32, start: impl FnOnce(u64) -> tokio::task::AbortHandle) {
        self.last += 1;
        self.by_pid.insert(pid, (self.last, start(self.last)));
    }

    /// Stop watching every process not in `pids`.
    fn keep_only(&mut self, pids: &HashSet<u32>) {
        self.by_pid.retain(|pid, (_, handle)| {
            let keep = pids.contains(pid);
            if !keep {
                handle.abort();
            }
            keep
        });
    }

    fn fired(&mut self, pid: u32, watch: u64) {
        if self.by_pid.get(&pid).is_some_and(|(seq, _)| *seq == watch) {
            self.by_pid.remove(&pid);
        }
    }
}

impl App {
    /// Kick a directory walk for one path's sessions. This is what finds
    /// sessions that appeared or disappeared; [`Self::refresh_visible_sessions`]
    /// is what keeps the ones already on screen current.
    pub(super) fn scan_sessions(&mut self, path: &str) {
        // One scan per path at a time: bouncing across the sidebar must not
        // stack duplicate directory walks for content the cache already shows.
        if !self.scans.sessions.request(&path.to_string()) {
            return;
        }
        let session_path = path.to_string();
        let event_path = path.to_string();
        // Cloned here so the task needs nothing from state: pins are the app's
        // to own, the scan only honours them.
        let pinned = self.state.pinned_for(path);
        // A workspace lists its whole tree: every session started anywhere
        // inside it, and every one in its repositories' worktrees (issue #74
        // R7), which live outside its folder.
        let under = self.is_workspace_path(path);
        let worktrees = self
            .state
            .workspaces()
            .iter()
            .find(|w| w.path == path)
            .map(|w| self.workspace_worktree_paths(w.id))
            .unwrap_or_default();
        self.tx.send_from_blocking(
            move || {
                if under {
                    claude_session::get_sessions_tree_with_pins(
                        &session_path,
                        &worktrees,
                        SESSION_LIMIT,
                        &pinned,
                    )
                } else {
                    claude_session::get_sessions_with_pins(&session_path, SESSION_LIMIT, &pinned)
                }
            },
            move |sessions| AppEvent::Sessions {
                path: event_path,
                sessions,
            },
        );
    }

    /// Ask where every Claude session is running — stamped tmux windows plus
    /// plugin heartbeats — off the loop: now, or right after the scan already
    /// running, whose picture may miss what prompted this.
    pub(super) fn request_live_scan(&mut self) {
        if !self.scans.live.request(&()) {
            return;
        }
        // A real scan reads the machine's processes and sweeps stale
        // heartbeats in the real home: unit tests fold scans by hand.
        if cfg!(test) {
            return;
        }
        self.tx
            .send_from_blocking(crate::services::live::snapshot_checked, |sessions| {
                AppEvent::LiveSessions {
                    sessions: sessions.flatten(),
                }
            });
    }

    /// Watch every live claude process for its exit, and stop watching the
    /// ones the map no longer holds. A process that is already gone when its
    /// watch is asked for is a scan now; a platform that cannot watch exits
    /// says so once and leaves the clock to it.
    fn sync_exit_watches(&mut self) {
        let pids: HashSet<u32> = self
            .live
            .sessions
            .values()
            .flat_map(|live| live.copies().map(|copy| copy.pid))
            .filter(|pid| *pid > 1)
            .collect();
        self.live.exit_watches.keep_only(&pids);
        // Unit tests have no runtime to spawn on and no process to watch.
        if cfg!(test) || self.live.exits_unwatched {
            return;
        }
        let mut gone = false;
        for pid in pids {
            if self.live.exit_watches.has(pid) {
                continue;
            }
            match crate::services::pid_watch::watch(pid) {
                Ok(crate::services::pid_watch::Watch::Pending(fd)) => {
                    let tx = self.tx.clone();
                    self.live.exit_watches.add(pid, |watch| {
                        tokio::spawn(async move {
                            crate::services::pid_watch::exited(fd).await;
                            tx.send(AppEvent::ClaudeExited { pid, watch });
                        })
                        .abort_handle()
                    });
                }
                Ok(crate::services::pid_watch::Watch::Exited) => gone = true,
                Err(crate::services::pid_watch::Unavailable(reason)) => {
                    self.live.exits_unwatched = true;
                    self.live.exit_watches.keep_only(&HashSet::new());
                    self.notify(
                        format!(
                            "Claude exits cannot be watched here ({reason}); forestui \
                             re-checks every few seconds while an agent works"
                        ),
                        Severity::Warning,
                    );
                    break;
                }
            }
        }
        if gone {
            self.request_live_scan();
        }
    }

    /// Whether a live scan is in flight, resetting it to `reset` — for tests
    /// that ask whether something started one.
    #[cfg(test)]
    pub(super) fn live_scan_in_flight_for_test(&mut self, reset: bool) -> bool {
        let running = self.scans.live.is_running(&());
        self.scans.live.forget_running();
        if reset {
            let _ = self.scans.live.request(&());
        }
        running
    }

    /// Which session card the focused detail control belongs to, if any.
    /// Read from the drawn snapshot, like every other act on the focus.
    fn focused_session_index(&self) -> Option<usize> {
        match self.pane.drawn.get(self.pane.index)? {
            (DetailItem::Action(action), _) => action.session(),
            _ => None,
        }
    }

    /// Move the pinned session under the cursor one slot up or down within
    /// the pinned block, keeping the cursor on the card it moved with.
    /// Returns false when the cursor is not on a pinned card, so the caller
    /// can let the key fall through.
    pub(super) fn move_focused_pin(&mut self, delta: isize) -> bool {
        let Some(path) = self.state.selected_path() else {
            return false;
        };
        let Some(index) = self.focused_session_index() else {
            return false;
        };
        let Some(id) = self
            .sessions
            .as_ref()
            .and_then(|list| list.get(index))
            .map(|s| s.id.clone())
        else {
            return false;
        };
        if !self.state.is_pinned(&path, &id) {
            return false;
        }
        if !self.state.move_pin(&path, &id, delta) {
            // Pinned but already at the end of the pinned block: the key was
            // still for us, it just has nowhere to go.
            return true;
        }
        self.sort_visible_sessions();
        self.follow_moved_card(&id);
        self.report_save_error();
        self.redraw = true;
        true
    }

    /// The focused card moved: put the cursor back on the control it was on.
    /// Found in the pane as it will be drawn, not computed: cards differ in how
    /// many controls they carry, so what passed decides how far this one moved.
    fn follow_moved_card(&mut self, session_id: &str) {
        let Some((DetailItem::Action(action), _)) = self.pane.drawn.get(self.pane.index) else {
            return;
        };
        let action = action.clone();
        let Some(card) = self
            .sessions
            .as_ref()
            .and_then(|list| list.iter().position(|s| s.id == session_id))
        else {
            return;
        };
        let items = detail::drawn(&detail::content(self));
        let mine = |item: &DetailItem| match item {
            DetailItem::Action(a) => a.session() == Some(card),
            DetailItem::Field(_) => false,
        };
        let same = DetailItem::Action(action.with_session(card));
        // The card's first control stands in for one that went meanwhile (the
        // session started or stopped since the last frame).
        let target = items
            .iter()
            .position(|(item, _)| *item == same)
            .or_else(|| items.iter().position(|(item, _)| mine(item)));
        if let Some(target) = target {
            self.pane.index = target;
            self.pane.follow_focus = true;
        }
        // The next key may come before the next frame and must act on the cards
        // as they stand now. A click cannot: it was aimed at the old frame.
        self.pane.drawn = items;
        self.frame.hits.clear();
    }

    /// Re-sort the visible session list around the current pin order.
    pub(super) fn sort_visible_sessions(&mut self) {
        let Some(path) = self.state.selected_path() else {
            return;
        };
        let pinned = self.state.pinned_for(&path);
        if let Some(list) = self.sessions.as_mut() {
            claude_session::sort_sessions(list, &pinned);
        }
    }

    /// Re-read every session card on screen, each in its own task.
    ///
    /// Coming back to forestui is exactly when the conversations it lists have
    /// moved on: turns were taken in other windows while it sat in the
    /// background. One task per card means each answers as soon as its own
    /// transcript is read, and the card carries a spinner until it does — so
    /// the pane fills in rather than sitting still and then blinking.
    pub fn refresh_visible_sessions(&mut self) {
        let Some(path) = self.state.selected_path() else {
            return;
        };
        // A directory walk alongside, for sessions that were started or removed
        // while we were away; the per-card reads cannot see those.
        self.scan_sessions(&path);

        let Some(sessions) = self.sessions.as_ref() else {
            return;
        };
        // A workspace's cards are found the way its list was: in any folder
        // below it, so a transcript not filed under its own cwd's folder is
        // not dropped by the refresh and re-added by the next scan — and a
        // card from a repository's worktree at that worktree.
        let scopes: Vec<(String, SessionScope)> = sessions
            .iter()
            .map(|s| (s.id.clone(), self.session_scope(&path, s)))
            .collect();
        for (id, scope) in scopes {
            if !self.scans.cards.insert(id.clone()) {
                continue;
            }
            let read_id = id.clone();
            let event_path = path.clone();
            self.tx.send_from_blocking(
                move || claude_session::refresh_one(&scope, &read_id),
                move |session| AppEvent::SessionRefreshed {
                    path: event_path,
                    id,
                    session: Box::new(session.flatten()),
                },
            );
        }
    }

    /// Put a re-read session in place of its card, if it still has one.
    fn replace_card(&mut self, session_id: &str, fresh: ClaudeSession) {
        let mut cards = self.sessions.iter_mut().flatten();
        if let Some(slot) = cards.find(|s| s.id == session_id) {
            *slot = fresh;
        }
    }

    /// Take a session's card off the pane.
    fn drop_card(&mut self, session_id: &str) {
        if let Some(list) = self.sessions.as_mut() {
            list.retain(|s| s.id != session_id);
        }
    }

    pub(super) fn fold_session_refreshed(
        &mut self,
        path: String,
        id: String,
        session: Option<ClaudeSession>,
    ) {
        self.scans.cards.remove(&id);
        // A result for a selection the user has already left is not
        // wrong, just irrelevant — and folding it would put another
        // path's conversation into this pane. Keyed on the pane's own
        // path, as the directory scan is: two notions of "current"
        // eventually disagree.
        if path != self.meta.path {
            return;
        }
        if self.sessions.is_some() {
            match session {
                // Gone from disk: drop the card rather than leave a
                // Resume button pointing at nothing.
                None => self.drop_card(&id),
                Some(fresh) => self.replace_card(&id, fresh),
            }
            // A turn taken while we were away makes a session the most
            // recent one — within the recency half of the list, which
            // pins always precede.
            self.sort_visible_sessions();
        }
    }

    pub(super) fn fold_sessions(&mut self, path: String, sessions: Option<Vec<ClaudeSession>>) {
        // Release the guard even for a result the checks below drop.
        let owed = self.scans.sessions.finish(&path);
        // Something changed while this scan ran: look once more.
        if owed && path == self.meta.path {
            self.scan_sessions(&path);
        }
        // A failed scan (None) keeps whatever the cache painted; an
        // empty *successful* scan is real content and lands normally.
        if let Some(mut sessions) = sessions
            && path == self.meta.path
        {
            // The scan already sorted around the pins it was handed,
            // but a pin toggled while it ran wins here.
            claude_session::sort_sessions(&mut sessions, &self.state.pinned_for(&path));
            if self.sessions.as_deref() != Some(sessions.as_slice()) {
                // Claims its own repaint: a rescan almost always finds
                // exactly what is already on screen.
                self.sessions = Some(sessions);
                self.note_missing_homes();
                self.redraw = true;
            }
        }
    }

    pub(super) fn fold_live_sessions(&mut self, sessions: Option<Vec<LiveSession>>) {
        let owed = self.scans.live.finish(&());
        let Some(sessions) = sessions else {
            // Nothing was learned; a scan asked for meanwhile still runs.
            if owed {
                self.request_live_scan();
            }
            return;
        };
        // The snapshot already decided what counts as live: a window
        // whose Claude exited stays out (that session is free again —
        // holding it hostage to a shell prompt helped nobody), and a
        // heartbeat only survives while its claude process does.
        let mut fresh: HashMap<String, crate::services::live::LiveSession> = sessions
            .into_iter()
            .map(|session| (session.session_id.clone(), session))
            .collect();
        for (id, session) in &mut fresh {
            if let Some(before) = self.live.sessions.get(id)
                && before.seq == session.seq
            {
                session.activity.settle(&before.activity);
            }
        }
        // A resumed session the live map now shows is guarded by the
        // map itself (Go to tab); its hold is no longer needed.
        self.resumes.settle(&fresh);
        // Claims its own repaint: a live scan usually finds exactly
        // the map it replaced.
        if fresh != self.live.sessions {
            self.live.sessions = fresh;
            self.redraw = true;
        }
        self.agents_fold_live();
        if owed {
            self.request_live_scan();
        }
        self.sync_exit_watches();
    }

    pub(super) fn fold_claude_exited(&mut self, pid: u32, watch: u64) {
        self.live.exit_watches.fired(pid, watch);
        self.request_live_scan();
    }

    pub(super) fn fold_session_deleted(
        &mut self,
        path: String,
        session_id: String,
        title: String,
        result: Result<(), String>,
    ) {
        self.resumes.end_check(&session_id);
        match result {
            Ok(()) => {
                // The pin dies with the transcript, whichever path it was
                // pinned under — this is the one the card was deleted from.
                self.state.remove_pin(&path, &session_id);
                if path == self.meta.path {
                    self.drop_card(&session_id);
                }
                self.notify(
                    format!("Deleted session '{}'", crate::util::truncate(&title, 40)),
                    Severity::Information,
                );
            }
            Err(error) => self.notify(
                format!("Could not delete the session: {error}"),
                Severity::Error,
            ),
        }
        self.quit_if_settled();
    }

    pub(super) fn fold_session_renamed(
        &mut self,
        path: String,
        session_id: String,
        session: Option<ClaudeSession>,
        result: Result<(), String>,
    ) {
        match result {
            Ok(()) => {
                // Not re-sorted: a rename adds no turn, so the card stays
                // where the user is looking at it.
                if path == self.meta.path
                    && let Some(fresh) = session
                {
                    self.replace_card(&session_id, fresh);
                }
                self.notify("Session renamed", Severity::Information);
            }
            Err(error) => self.notify(
                format!("Could not rename the session: {error}"),
                Severity::Error,
            ),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::app::Action;
    use crate::app::Focus;
    use crate::app::detail;
    use crate::app::test_support::{
        a_live_elsewhere, a_live_window, a_session, app_with_fixture, app_with_settings, key,
        snapshot_drawn,
    };
    use ratatui::crossterm::event::KeyCode;

    /// Coming back to the window is when the conversations on screen have
    /// moved on, so each card on screen is re-read and says so while it is.
    #[tokio::test]
    async fn focus_return_refreshes_every_session_on_screen() {
        let (_dir, mut app) = app_with_fixture();
        app.sessions = Some(vec![a_session("one"), a_session("two")]);

        app.handle_event(AppEvent::Term(
            ratatui::crossterm::event::Event::FocusGained,
        ));

        assert_eq!(
            app.scans.cards.len(),
            2,
            "focus return did not re-read the cards on screen"
        );

        // The tick re-checks nothing: transcripts are watched (issue #74),
        // and no number of ticks starts a scan or raises a spinner.
        app.scans.cards.clear();
        app.scans.sessions.forget_running();
        for _ in 0..200 {
            app.handle_event(AppEvent::Tick);
        }
        assert!(
            app.scans.cards.is_empty(),
            "the tick must not raise per-card spinners"
        );
        assert!(
            app.scans.sessions.is_idle(),
            "the tick must not scan sessions; folder events do"
        );
    }

    /// The scan runs on a timer and almost always finds what is already on
    /// screen. Repainting for that is what the tick's whole design is against.
    #[tokio::test]
    async fn a_scan_that_changes_nothing_does_not_repaint() {
        let (_dir, mut app) = app_with_fixture();
        // The fold keys on the pane's own path, which is what a late result for
        // a selection the user has left is checked against.
        let path = app.state.selected_path().expect("a selection");
        app.meta.path = path.clone();
        let sessions = vec![a_session("one")];
        app.sessions = Some(sessions.clone());

        app.redraw = false;
        app.handle_event(AppEvent::Sessions {
            path: path.clone(),
            sessions: Some(sessions),
        });
        assert!(!app.redraw, "an unchanged scan repainted");

        app.handle_event(AppEvent::Sessions {
            path,
            sessions: Some(vec![a_session("one"), a_session("two")]),
        });
        assert!(
            app.redraw,
            "a scan that found a new session did not repaint"
        );
    }

    /// Each card lands on its own, so the fold replaces one entry and leaves
    /// the rest alone — and a session that took a turn while we were away
    /// becomes the newest, which is where the list puts it.
    #[tokio::test]
    async fn a_refreshed_session_replaces_its_own_card_and_reorders() {
        let (_dir, mut app) = app_with_fixture();
        let path = app.state.selected_path().expect("a selection");
        app.meta.path = path.clone();
        let mut older = a_session("one");
        older.last_timestamp = chrono::Utc::now() - chrono::Duration::hours(2);
        app.sessions = Some(vec![a_session("two"), older]);
        app.scans.cards.insert("one".to_string());

        let mut moved_on = a_session("one");
        moved_on.title = "renamed while we were away".to_string();
        moved_on.message_count = 99;
        app.handle_event(AppEvent::SessionRefreshed {
            path: path.clone(),
            id: "one".to_string(),
            session: Box::new(Some(moved_on)),
        });

        assert!(app.scans.cards.is_empty(), "spinner never cleared");
        let list = app.sessions.as_ref().expect("sessions");
        assert_eq!(list.len(), 2, "a refresh must not add or drop cards");
        assert_eq!(list[0].id, "one", "the session that just moved is newest");
        assert_eq!(list[0].title, "renamed while we were away");
        assert_eq!(list[1].id, "two", "the other card is untouched");
    }

    /// A transcript deleted while forestui was in the background leaves a card
    /// whose Resume button points at nothing.
    #[tokio::test]
    async fn a_session_that_vanished_loses_its_card() {
        let (_dir, mut app) = app_with_fixture();
        let path = app.state.selected_path().expect("a selection");
        app.meta.path = path.clone();
        app.sessions = Some(vec![a_session("one"), a_session("two")]);
        app.scans.cards.insert("one".to_string());

        app.handle_event(AppEvent::SessionRefreshed {
            path,
            id: "one".to_string(),
            session: Box::new(None),
        });

        let list = app.sessions.as_ref().expect("sessions");
        assert_eq!(list.len(), 1);
        assert_eq!(list[0].id, "two");
    }

    /// A scan that could not be taken says nothing: the map stays as it
    /// was, rather than reading every live session as stopped — which would
    /// put Claude back on their cards and Del back in reach.
    #[tokio::test]
    async fn a_failed_live_scan_keeps_the_map() {
        let (_dir, mut app) = app_with_fixture();
        app.handle_event(AppEvent::LiveSessions {
            sessions: Some(vec![a_live_window("one")]),
        });
        app.handle_event(AppEvent::LiveSessions { sessions: None });
        assert!(app.live.sessions.contains_key("one"));
        app.handle_event(AppEvent::LiveSessions {
            sessions: Some(Vec::new()),
        });
        assert!(app.live.sessions.is_empty(), "a scan that ran still counts");
    }

    /// Pinning floats the card to the top; K/J rearrange within the pinned
    /// block, from whichever of the card's controls holds the cursor.
    #[tokio::test]
    async fn pins_reorder_the_list_and_follow_the_keys() {
        let (_dir, mut app) = app_with_fixture();
        let path = app.state.selected_path().expect("a selection");
        app.meta.path = path.clone();
        let mut old = a_session("old");
        old.last_timestamp = chrono::Utc::now() - chrono::Duration::hours(10);
        app.sessions = Some(vec![a_session("new"), old]);

        // Pin the older session: it leads the list.
        app.run_action(Action::TogglePinSession(1));
        assert!(app.state.is_pinned(&path, "old"));
        assert_eq!(app.sessions.as_ref().unwrap()[0].id, "old");

        // Pin the other one too (now at index 1) and move it up with K.
        app.run_action(Action::TogglePinSession(1));
        assert_eq!(app.state.pinned_for(&path), vec!["old", "new"]);

        // The cursor sits on a control of the second pinned card.
        app.pane.drawn = detail::drawn(&detail::content(&app));
        let second_card_control = app
            .pane
            .drawn
            .iter()
            .position(|(item, _)| *item == DetailItem::Action(Action::ResumeSession(1)))
            .expect("the second card renders");
        app.focus = Focus::Detail;
        app.pane.index = second_card_control;

        app.handle_key(key(KeyCode::Char('K')));
        assert_eq!(app.state.pinned_for(&path), vec!["new", "old"]);
        assert_eq!(app.sessions.as_ref().unwrap()[0].id, "new");

        // The cursor rode along: it now points at the same control on the
        // card's new position, one card-width up.
        let per_card = 5 + app.settings.custom_buttons.len();
        assert_eq!(app.pane.index, second_card_control - per_card);

        // On an unpinned card the key falls through to the (absent) binding.
        app.sessions.as_mut().unwrap().push(a_session("loose"));
        app.pane.drawn = detail::drawn(&detail::content(&app));
        let loose_control = app
            .pane
            .drawn
            .iter()
            .position(|(item, _)| *item == DetailItem::Action(Action::ResumeSession(2)))
            .expect("the loose card renders");
        app.pane.index = loose_control;
        app.handle_key(key(KeyCode::Char('J')));
        assert_eq!(app.state.pinned_for(&path), vec!["new", "old"]);
    }

    /// Cards differ in how many controls they carry: a stopped session has its
    /// launchers, a live one a tab to go to (one per tab when it runs twice) or
    /// nothing to go to at all. Whatever passes whatever, the cursor stays on
    /// the same control of the same card.
    #[tokio::test]
    async fn the_cursor_stays_on_its_control_when_a_pin_moves() {
        let button = |label: &str| crate::models::CustomClaudeButton {
            label: label.into(),
            prefix: label.into(),
            command: "claude".into(),
        };
        let kinds = ["stopped", "live", "two-tabs", "elsewhere"];
        for buttons in [vec![], vec![button("a"), button("b")]] {
            let settings = crate::models::Settings {
                custom_buttons: buttons,
                ..Default::default()
            };
            for (first, second) in kinds
                .iter()
                .flat_map(|a| kinds.iter().map(move |b| (*a, *b)))
            {
                let (_dir, mut app) = app_with_settings(settings.clone());
                let path = app.state.selected_path().expect("a selection");
                app.meta.path = path.clone();
                app.focus = Focus::Detail;
                // The kind is the id's first word. A third pinned card and an
                // unpinned one stand below.
                let ids = [
                    format!("{first} 0"),
                    format!("{second} 1"),
                    "stopped 2".to_string(),
                    "live 3".to_string(),
                ];
                for id in &ids {
                    let mut live = match id.split(' ').next() {
                        Some("live" | "two-tabs") => a_live_window(id),
                        Some("elsewhere") => a_live_elsewhere(id, 99),
                        _ => continue,
                    };
                    if id.starts_with("two-tabs") {
                        live.others.push(crate::services::live::LiveCopy {
                            place: crate::services::live::LivePlace::Window {
                                window_id: "@9".into(),
                                window_name: "x".into(),
                            },
                            pid: 5,
                            window_index: "4".into(),
                            pane: String::new(),
                            suspended: false,
                        });
                    }
                    app.live.sessions.insert(id.clone(), live);
                }
                app.sessions = Some(ids.iter().map(|id| a_session(id)).collect());
                for id in &ids[..3] {
                    app.state.toggle_pin(&path, id);
                }
                app.sort_visible_sessions();
                snapshot_drawn(&mut app);

                let label = |app: &App| -> (String, String) {
                    let (DetailItem::Action(action), _) = &app.pane.drawn[app.pane.index] else {
                        panic!("a control has the cursor");
                    };
                    let card = action.session().expect("one of a card's");
                    (
                        app.sessions.as_ref().unwrap()[card].id.clone(),
                        format!("{:?}", action.clone().with_session(0)),
                    )
                };
                let order = |app: &App| -> Vec<String> { app.state.pinned_for(&path) };
                let cards: Vec<usize> = (0..app.pane.drawn.len())
                    .filter(|i| {
                        matches!(&app.pane.drawn[*i].0, DetailItem::Action(a)
                            if a.session().is_some_and(|card| card < 2))
                    })
                    .collect();
                for index in cards {
                    let before = order(&app);
                    app.pane.index = index;
                    let control = label(&app);
                    let at = |app: &App| order(app).iter().position(|id| *id == control.0);
                    // To the top and past it, to the bottom and past it, and
                    // back: with a frame in between, or two keys in one batch.
                    for (press, step) in "KKJJJK".chars().zip(0..) {
                        let was = at(&app).unwrap();
                        app.pane.follow_focus = false;
                        app.handle_key(key(KeyCode::Char(press)));
                        let want = if press == 'K' {
                            was.saturating_sub(1)
                        } else {
                            (was + 1).min(2)
                        };
                        assert_eq!(at(&app), Some(want), "{control:?} {press}");
                        if step % 2 == 0 {
                            snapshot_drawn(&mut app);
                        }
                        assert_eq!(label(&app), control, "{first} and {second}, {press}");
                        assert_eq!(app.pane.follow_focus, want != was, "the view follows");
                    }
                    while order(&app) != before {
                        let from = order(&app);
                        let wrong = (0..3).find(|i| from[*i] != before[*i]).unwrap();
                        let back = from.iter().position(|id| *id == before[wrong]).unwrap();
                        app.state
                            .move_pin(&path, &before[wrong], wrong as isize - back as isize);
                    }
                    app.sort_visible_sessions();
                    snapshot_drawn(&mut app);
                }
            }
        }
    }

    /// The view goes along when the card leaves it, and a click that was
    /// already under way when the cards moved hits nothing.
    #[tokio::test]
    async fn the_view_follows_a_moved_pin() {
        use ratatui::{Terminal, backend::TestBackend};
        let (_dir, mut app) = app_with_fixture();
        let path = app.state.selected_path().expect("a selection");
        app.meta.path = path.clone();
        app.focus = Focus::Detail;
        let ids = ["a", "b", "c", "d"];
        app.sessions = Some(ids.iter().map(|id| a_session(id)).collect());
        for id in ids {
            app.state.toggle_pin(&path, id);
        }
        app.live.sessions.insert("b".into(), a_live_window("b"));
        app.sort_visible_sessions();
        let mut terminal = Terminal::new(TestBackend::new(110, 24)).unwrap();
        let mut draw = |app: &mut App| {
            app.clear_hits();
            terminal.draw(|f| crate::ui::draw(f, app)).unwrap();
        };
        draw(&mut app);
        app.pane.index = app
            .pane
            .drawn
            .iter()
            .position(|(item, _)| *item == DetailItem::Action(Action::DeleteSession(3)))
            .unwrap();
        app.pane.follow_focus = true;
        draw(&mut app);
        let scroll = app.pane.scroll;
        for _ in 0..3 {
            app.handle_key(key(KeyCode::Char('K')));
            assert!(app.frame.hits.is_empty());
            draw(&mut app);
            assert!(
                app.frame
                    .hits
                    .iter()
                    .any(|hit| hit.target == crate::app::HitTarget::DetailItem(app.pane.index)),
                "the focused control is on screen"
            );
        }
        assert_eq!(app.sessions.as_ref().unwrap()[0].id, "d");
        assert!(app.pane.scroll < scroll, "scrolled up along with the card");
    }

    /// The live scan's fold replaces the map and repaints only on change.
    #[tokio::test]
    async fn the_live_scan_folds_quietly_when_nothing_changed() {
        let (_dir, mut app) = app_with_fixture();
        let sessions = vec![a_live_window("one"), a_live_elsewhere("two", 99)];

        app.redraw = false;
        app.handle_event(AppEvent::LiveSessions {
            sessions: Some(sessions.clone()),
        });
        assert!(app.redraw, "the first result changes the frame");
        assert_eq!(app.live.sessions.len(), 2);

        app.redraw = false;
        app.handle_event(AppEvent::LiveSessions {
            sessions: Some(sessions),
        });
        assert!(!app.redraw, "an identical sweep must not repaint");

        // A session that ended disappears from the map wholesale.
        app.handle_event(AppEvent::LiveSessions {
            sessions: Some(Vec::new()),
        });
        assert!(app.live.sessions.is_empty());
    }

    /// A late answer for a selection the user has already left must not put
    /// another path's conversation into this pane.
    #[tokio::test]
    async fn a_refresh_for_another_path_is_dropped() {
        let (_dir, mut app) = app_with_fixture();
        app.sessions = Some(vec![a_session("one")]);
        app.scans.cards.insert("one".to_string());

        app.handle_event(AppEvent::SessionRefreshed {
            path: "/somewhere/else".to_string(),
            id: "one".to_string(),
            session: Box::new(Some(a_session("intruder"))),
        });

        let list = app.sessions.as_ref().expect("sessions");
        assert_eq!(list.len(), 1);
        assert_eq!(list[0].id, "one", "another path's result was folded in");
        assert!(
            app.scans.cards.is_empty(),
            "the spinner must clear even for a result that is dropped"
        );
    }

    /// With no timer to catch up, a change that lands while a scan runs must
    /// queue one more scan rather than be dropped by the in-flight guard.
    #[tokio::test]
    async fn a_change_during_a_scan_queues_one_more() {
        let (_dir, mut app) = app_with_fixture();
        let repo_id = app.state.repositories()[0].id;
        app.scans.worktrees.forget_running();
        app.scan_worktrees(repo_id);
        app.scan_worktrees(repo_id);
        assert!(app.scans.worktrees.is_owed(&repo_id));
        app.handle_event(AppEvent::WorktreesScanned {
            repo_id,
            epoch: 0,
            listed: None,
        });
        assert!(app.scans.worktrees.is_running(&repo_id), "rescanned");
        assert!(!app.scans.worktrees.is_owed(&repo_id));

        let path = app.state.selected_path().expect("a selection");
        app.meta.path = path.clone();
        app.scans.sessions.forget_running();
        app.scan_sessions(&path);
        app.scan_sessions(&path);
        app.handle_event(AppEvent::Sessions {
            path: path.clone(),
            sessions: None,
        });
        assert!(app.scans.sessions.is_running(&path), "rescanned");
        assert!(!app.scans.sessions.is_owed(&path));
    }

    #[tokio::test]
    async fn a_failed_session_scan_keeps_what_the_cache_painted() {
        let (_dir, mut app) = app_with_fixture();
        app.meta.path = "/current".into();
        app.sessions = Some(vec![]);

        app.handle_event(AppEvent::Sessions {
            path: "/current".into(),
            sessions: None,
        });
        assert!(
            app.sessions.is_some(),
            "a panicked scan must not overwrite painted content"
        );
    }
}
