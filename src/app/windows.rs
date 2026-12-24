//! The user's window actions — open an editor, a terminal, a Claude, go to a
//! tab, rename one — run one after another on a thread of their own.
//!
//! Off the main loop because every tmux call waits for its reply, up to five
//! seconds each when tmux is not answering. One at a time and in order because
//! both "is this name free" and "is the editor already open" read the windows
//! first: two opens side by side would take the same name, or start two editors
//! on one folder.

use super::App;
use crate::event::{AppEvent, EventTx, Severity};
use crate::services::live::{ScansHeld, hold_window_scans};
use crate::services::tmux::NotOpened;
use crate::services::tmux_control::Failure;
use crate::services::windows::{WindowOutcome, WindowRequest};
use std::collections::VecDeque;
use std::sync::mpsc;
use std::time::Instant;

/// The requests handed over and not answered yet, oldest first.
pub struct WindowQueue {
    pending: VecDeque<WindowRequest>,
    worker: Worker,
}

enum Worker {
    Thread(mpsc::Sender<(WindowRequest, Instant)>),
    /// Carry requests out at once: most tests only want what follows.
    #[cfg(test)]
    Inline,
    /// Leave requests pending; the test plays tmux and sends the answers.
    #[cfg(test)]
    Held,
}

impl WindowQueue {
    pub fn start(tx: EventTx) -> Self {
        #[cfg(test)]
        {
            let _ = tx;
            Self {
                pending: VecDeque::new(),
                worker: Worker::Inline,
            }
        }
        #[cfg(not(test))]
        {
            let late = tx.clone();
            Self::with_worker(tx, move |request, scans| {
                let (tx, asked) = (late.clone(), request.clone());
                request.perform(
                    scans,
                    Box::new(move |window| {
                        tx.send(AppEvent::WindowLate {
                            request: asked,
                            window,
                        });
                    }),
                )
            })
        }
    }

    /// A plain thread, not a tokio task: a request can take as long as tmux
    /// does, and nothing the runtime runs should wait behind it.
    fn with_worker(
        tx: EventTx,
        perform: impl Fn(&WindowRequest, &ScansHeld) -> WindowOutcome + Send + 'static,
    ) -> Self {
        let (sender, requests) = mpsc::channel::<(WindowRequest, Instant)>();
        std::thread::spawn(move || {
            // When tmux last left a request unanswered.
            let mut silent_at: Option<Instant> = None;
            for (request, asked) in requests {
                // Held until the answer is on its way, so that a live scan
                // cannot show the new window before the loop knows its tag.
                let scans = hold_window_scans();
                // Whatever was asked while tmux was already not answering goes
                // down with it. Repeated presses on a dead tmux would
                // otherwise each wait out their own timeout, and all open at
                // once, long after, when it comes back.
                let outcome = if silent_at.is_some_and(|at| asked < at) {
                    request.unanswered(false)
                } else {
                    let work = std::panic::AssertUnwindSafe(|| perform(&request, &scans));
                    let outcome =
                        std::panic::catch_unwind(work).unwrap_or_else(|_| request.unanswered(true));
                    if outcome.is_unanswered() {
                        silent_at = Some(Instant::now());
                    }
                    outcome
                };
                tx.send(AppEvent::WindowDone(outcome));
            }
        });
        Self {
            pending: VecDeque::new(),
            worker: Worker::Thread(sender),
        }
    }

    pub fn is_idle(&self) -> bool {
        self.pending.is_empty()
    }
}

impl App {
    /// Hand a request to the queue. What follows from it is
    /// [`Self::fold_window_done`]'s.
    pub(super) fn request_window(&mut self, request: WindowRequest) {
        // A second press while the editor is still on its way asks for what is
        // already coming — unless something else was asked for since: then it
        // means "back to the editor", and the queue finds it open.
        if let WindowRequest::Editor { path, .. } = &request
            && let Some(WindowRequest::Editor { path: last, .. }) = self.windows.pending.back()
            && last == path
        {
            return;
        }
        self.windows.pending.push_back(request.clone());
        match &self.windows.worker {
            Worker::Thread(sender) => {
                if sender.send((request, Instant::now())).is_err() {
                    self.fold_window_done(WindowOutcome::NotOpened(NotOpened::Refused));
                }
            }
            #[cfg(test)]
            Worker::Inline => {
                let outcome = request.perform(&hold_window_scans(), Box::new(|_| {}));
                self.fold_window_done(outcome);
            }
            #[cfg(test)]
            Worker::Held => {}
        }
    }

    /// The oldest request was answered. Nothing here asks what is selected:
    /// the window is there whatever the user moved on to meanwhile, and even
    /// if its worktree is gone.
    pub(super) fn fold_window_done(&mut self, outcome: WindowOutcome) {
        let Some(request) = self.windows.pending.pop_front() else {
            return;
        };
        if let WindowOutcome::Opened { window_id, tag, .. } = &outcome {
            self.agents_track_window(window_id, tag);
        }
        if let Some(id) = request.resumes() {
            match &outcome {
                WindowOutcome::Opened { .. } | WindowOutcome::NotOpened(NotOpened::Unknown) => {
                    self.resumes.hold(id);
                }
                // Its window may open whenever tmux recovers, and only then
                // is there a Claude to see: held until the late answer.
                WindowOutcome::NotOpened(NotOpened::Overdue) => {}
                // Nothing started: a retry must not be told "already resuming".
                _ => self.resumes.release(id),
            }
        }
        // It may have opened, or gone through, after all: the scan will tell.
        if matches!(
            outcome,
            WindowOutcome::NotOpened(NotOpened::Overdue | NotOpened::Unknown)
                | WindowOutcome::AlreadyRunning
                | WindowOutcome::NotDone(_)
        ) || matches!(request, WindowRequest::Rename { .. })
        {
            self.request_live_scan();
        }
        self.announce(&request, outcome);
        self.quit_if_settled();
    }

    /// tmux answered after all. The window is stamped by now, and counts like
    /// any other from here on.
    pub(super) fn fold_window_late(
        &mut self,
        request: &WindowRequest,
        window: Result<String, Failure>,
    ) {
        if let Ok(window_id) = &window {
            self.agents_track_window(window_id, request.tag());
        }
        if let Some(id) = request.resumes() {
            match window {
                Err(Failure::Refused) => self.resumes.release(id),
                // The connection ended: it may open yet, unseen.
                Ok(_) | Err(Failure::NoAnswer) => self.resumes.hold(id),
            }
        }
    }

    fn announce(&mut self, request: &WindowRequest, outcome: WindowOutcome) {
        const INFO: Severity = Severity::Information;
        let what = match request {
            WindowRequest::Editor { .. } => "editor",
            WindowRequest::Terminal { .. } => "terminal",
            WindowRequest::Files { .. } => "mc",
            WindowRequest::Claude(_) => "Claude",
            WindowRequest::Select { .. } | WindowRequest::Rename { .. } => "",
        };
        let (text, severity) = match (request, outcome) {
            (_, WindowOutcome::Opened { name, .. }) => (opened_message(request, &name), INFO),
            (_, WindowOutcome::Reused) => return,
            (_, WindowOutcome::Unreachable) => (
                "Could not switch to the editor window".to_string(),
                Severity::Error,
            ),
            (_, WindowOutcome::AlreadyRunning) => (
                "This session started somewhere else meanwhile, so it was not opened again".into(),
                Severity::Warning,
            ),
            (_, WindowOutcome::FolderGone) => (
                format!(
                    "Directory no longer exists: {}",
                    request.folder().unwrap_or_default()
                ),
                Severity::Error,
            ),
            // tmux could not be had at all: run the editor beside it.
            (
                WindowRequest::Editor { path, editor, .. },
                WindowOutcome::NotOpened(NotOpened::Refused),
            ) => return self.spawn_editor(editor, path),
            (_, WindowOutcome::NotOpened(NotOpened::Refused)) => {
                (format!("Failed to create {what} window"), Severity::Error)
            }
            (_, WindowOutcome::NotOpened(NotOpened::Silent)) => {
                return self.announce_silence(what);
            }
            (_, WindowOutcome::NotOpened(NotOpened::Overdue | NotOpened::Unknown)) => (
                format!(
                    "tmux did not answer: the {what} window may still open, so check the \
                     tabs before trying again"
                ),
                Severity::Warning,
            ),
            (WindowRequest::Select { name, announce, .. }, WindowOutcome::Done) => {
                if !announce {
                    return;
                }
                (format!("Switched to {name}"), INFO)
            }
            (WindowRequest::Rename { name, .. }, WindowOutcome::Done) => (
                format!("Window renamed to '{name}' — the session follows on its next prompt"),
                INFO,
            ),
            // The window closed between the scan and the click; the scan asked
            // for above redraws the card.
            (WindowRequest::Select { name, .. }, WindowOutcome::NotDone(Failure::Refused)) => {
                (format!("Window {name} is gone"), Severity::Warning)
            }
            (WindowRequest::Rename { .. }, WindowOutcome::NotDone(Failure::Refused)) => {
                ("Could not rename the window".to_string(), Severity::Error)
            }
            (_, WindowOutcome::NotDone(_)) => {
                ("tmux did not answer".to_string(), Severity::Warning)
            }
            (_, WindowOutcome::Done) => return,
        };
        self.notify(text, severity);
    }

    /// Whatever was asked for behind a silent tmux fails at once, and only a
    /// few notifications fit: one line for all of them, or they would push out
    /// the one saying that a window may still open.
    fn announce_silence(&mut self, what: &str) {
        const SAID: &str = "tmux did not answer, so ";
        let before = self.notifications.len();
        self.notifications.retain(|n| !n.text.starts_with(SAID));
        let rest = if self.notifications.len() < before {
            "those windows were not opened".to_string()
        } else {
            format!("the {what} window was not opened")
        };
        self.notify(format!("{SAID}{rest}"), Severity::Error);
    }

    /// Start the editor on its own, outside tmux: a GUI editor, or no tmux.
    pub(super) fn spawn_editor(&mut self, editor: &str, path: &str) {
        let mut parts = editor.split_whitespace();
        let Some(program) = parts.next() else {
            return;
        };
        match std::process::Command::new(program)
            .args(parts)
            .arg(path)
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .spawn()
        {
            Ok(_) => self.notify(format!("Opened in {program}"), Severity::Information),
            Err(_) => self.notify(format!("Editor '{editor}' not found"), Severity::Error),
        }
    }
}

fn opened_message(request: &WindowRequest, window: &str) -> String {
    match request {
        WindowRequest::Editor { editor, .. } => format!("Opened {editor} in {window}"),
        WindowRequest::Files { .. } => format!("Opened mc in {window}"),
        WindowRequest::Claude(claude) => {
            let verb = if claude.resume.is_some() {
                "Resuming"
            } else {
                "Started"
            };
            let label = match (&claude.custom, claude.yolo) {
                (Some(button), _) => format!(" ({})", button.label),
                (None, true) => " (YOLO)".to_string(),
                (None, false) => String::new(),
            };
            format!("{verb} Claude{label} in {window}")
        }
        _ => format!("Opened terminal in {window}"),
    }
}

#[cfg(test)]
impl WindowQueue {
    /// Nothing is answered until the test says so.
    pub fn held() -> Self {
        Self {
            pending: VecDeque::new(),
            worker: Worker::Held,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::app::Action;
    use crate::app::test_support::{a_live_window, a_session, app_with_fixture, key};
    use crate::event::test_channel;
    use ratatui::crossterm::event::KeyCode;
    use std::time::Duration;
    use tokio::sync::mpsc::UnboundedReceiver;

    fn held_app() -> (tempfile::TempDir, App) {
        let (dir, mut app) = app_with_fixture();
        app.windows = WindowQueue::held();
        // Nothing opens in a folder that is not there.
        for folder in ["demo", "forest/alpha", "forest/beta"] {
            std::fs::create_dir_all(dir.path().join(folder)).unwrap();
        }
        (dir, app)
    }

    fn answer(app: &mut App, outcome: WindowOutcome) {
        app.handle_event(AppEvent::WindowDone(outcome));
    }

    fn opened(id: &str, tag: &str) -> WindowOutcome {
        WindowOutcome::Opened {
            window_id: id.into(),
            name: "demo".into(),
            tag: tag.into(),
        }
    }

    fn said(app: &App) -> Vec<&str> {
        app.notifications.iter().map(|n| n.text.as_str()).collect()
    }

    fn editor(path: &str) -> WindowRequest {
        WindowRequest::Editor {
            name: "demo".into(),
            path: path.into(),
            // Never on PATH: a fallback shows as "not found".
            editor: "forestui-no-such-editor".into(),
        }
    }

    fn terminal(name: &str) -> WindowRequest {
        WindowRequest::Terminal {
            name: name.into(),
            path: "/tmp".into(),
        }
    }

    fn next(rx: &mut UnboundedReceiver<AppEvent>) -> WindowOutcome {
        let deadline = Instant::now() + Duration::from_secs(10);
        loop {
            match rx.try_recv() {
                Ok(AppEvent::WindowDone(outcome)) => return outcome,
                Ok(_) => {}
                Err(_) => {
                    assert!(Instant::now() < deadline, "no answer came");
                    std::thread::sleep(Duration::from_millis(1));
                }
            }
        }
    }

    /// A press only hands the request over; what follows waits for tmux.
    #[tokio::test]
    async fn nothing_is_said_or_tagged_before_tmux_answered() {
        let (_dir, mut app) = held_app();
        app.handle_key(key(KeyCode::Char('t')));
        assert_eq!(app.windows.pending.len(), 1);
        assert!(app.notifications.is_empty());
        assert!(app.agents.tag("@5").is_none());
        // The interface is alive meanwhile.
        app.handle_key(key(KeyCode::Down));
        app.handle_key(key(KeyCode::Char('s')));
        assert_eq!(app.modals.len(), 1);

        answer(&mut app, opened("@5", "term"));
        assert_eq!(app.agents.tag("@5"), Some("term"));
        assert_eq!(said(&app), ["Opened terminal in demo"]);
        assert!(app.windows.is_idle());
    }

    /// The real thread, with a tmux that takes its time: requests are handed
    /// over at once, run one at a time and answer in order.
    #[test]
    fn slow_opens_run_one_after_another() {
        let (tx, mut rx) = test_channel();
        let running = std::sync::atomic::AtomicUsize::new(0);
        let queue = WindowQueue::with_worker(tx, move |request, _| {
            use std::sync::atomic::Ordering::SeqCst;
            assert_eq!(running.fetch_add(1, SeqCst), 0, "two at once");
            std::thread::sleep(Duration::from_millis(60));
            running.fetch_sub(1, SeqCst);
            let WindowRequest::Terminal { name, .. } = request else {
                unreachable!()
            };
            opened(name, "term")
        });
        let Worker::Thread(sender) = &queue.worker else {
            unreachable!()
        };
        let asked = Instant::now();
        for name in ["@1", "@2", "@3"] {
            sender.send((terminal(name), Instant::now())).unwrap();
        }
        assert!(asked.elapsed() < Duration::from_millis(50), "nobody waited");
        for name in ["@1", "@2", "@3"] {
            assert_eq!(next(&mut rx), opened(name, "term"));
        }
    }

    /// What was asked while tmux was already silent is not tried after it:
    /// ten impatient presses must not open ten windows a minute later. A
    /// press made after the silence was noticed is tried again.
    #[test]
    fn requests_queued_behind_a_silent_tmux_go_down_with_it() {
        let (tx, mut rx) = test_channel();
        let (tried, tries) = mpsc::channel();
        let queue = WindowQueue::with_worker(tx, move |request, _| {
            tried.send(request.clone()).unwrap();
            std::thread::sleep(Duration::from_millis(50));
            WindowOutcome::NotOpened(NotOpened::Unknown)
        });
        let Worker::Thread(sender) = &queue.worker else {
            unreachable!()
        };
        for name in ["a", "b", "c"] {
            sender.send((terminal(name), Instant::now())).unwrap();
        }
        let unknown = WindowOutcome::NotOpened(NotOpened::Unknown);
        assert_eq!(next(&mut rx), unknown);
        assert_eq!(next(&mut rx), WindowOutcome::NotOpened(NotOpened::Silent));
        assert_eq!(next(&mut rx), WindowOutcome::NotOpened(NotOpened::Silent));
        sender.send((terminal("d"), Instant::now())).unwrap();
        assert_eq!(next(&mut rx), unknown);
        let tried: Vec<_> = tries.try_iter().collect();
        assert_eq!(tried, [terminal("a"), terminal("d")]);
    }

    /// Every request gets its answer, a panic included, or the queue would
    /// hold the quit and the resume for good.
    #[test]
    fn a_panic_is_an_answer_too() {
        let (tx, mut rx) = test_channel();
        let queue = WindowQueue::with_worker(tx, |request, _| match request {
            WindowRequest::Terminal { name, .. } if name == "bad" => panic!("as asked"),
            _ => WindowOutcome::Done,
        });
        let Worker::Thread(sender) = &queue.worker else {
            unreachable!()
        };
        sender.send((terminal("bad"), Instant::now())).unwrap();
        assert_eq!(next(&mut rx), WindowOutcome::NotOpened(NotOpened::Unknown));
        sender.send((terminal("good"), Instant::now())).unwrap();
        assert_eq!(next(&mut rx), WindowOutcome::Done);
    }

    /// The scan that could show a new window waits until its answer, which
    /// carries the tag, is on the way.
    #[test]
    fn a_live_scan_waits_for_the_answer() {
        let (tx, mut rx) = test_channel();
        let (begun, has_begun) = mpsc::channel();
        let queue = WindowQueue::with_worker(tx, move |_, _| {
            begun.send(()).unwrap();
            std::thread::sleep(Duration::from_millis(60));
            opened("@1", "term")
        });
        let Worker::Thread(sender) = &queue.worker else {
            unreachable!()
        };
        sender.send((terminal("x"), Instant::now())).unwrap();
        has_begun.recv().unwrap();
        drop(hold_window_scans());
        assert!(matches!(
            rx.try_recv(),
            Ok(AppEvent::WindowDone(WindowOutcome::Opened { .. }))
        ));
    }

    #[tokio::test]
    async fn two_quick_presses_ask_for_one_editor() {
        let (_dir, mut app) = held_app();
        app.request_window(editor("/a"));
        app.request_window(editor("/a"));
        assert_eq!(app.windows.pending.len(), 1);
        app.request_window(editor("/b"));
        assert_eq!(app.windows.pending.len(), 2, "another folder's is its own");
        answer(&mut app, opened("@1", "edit"));
        answer(&mut app, opened("@2", "edit"));
        // Something else in between: the last press wins, so it is asked.
        app.request_window(editor("/a"));
        app.request_window(terminal("t"));
        app.request_window(editor("/a"));
        assert_eq!(app.windows.pending.len(), 3);
        for _ in 0..3 {
            answer(&mut app, WindowOutcome::Reused);
        }
        // Once answered, a press asks again: it goes to the open window.
        app.request_window(editor("/a"));
        assert_eq!(app.windows.pending.len(), 1);
        app.notifications.clear();
        answer(&mut app, WindowOutcome::Reused);
        assert!(app.notifications.is_empty(), "going there says it all");
    }

    /// Only a tmux that could not be had at all starts the editor beside it.
    /// Everything else may leave two editors on one folder.
    #[tokio::test]
    async fn only_a_refusal_starts_the_editor_outside_tmux() {
        use NotOpened::{Overdue, Refused, Silent, Unknown};
        for (outcome, fallback) in [
            (WindowOutcome::NotOpened(Refused), true),
            (WindowOutcome::NotOpened(Silent), false),
            (WindowOutcome::NotOpened(Overdue), false),
            (WindowOutcome::NotOpened(Unknown), false),
            (WindowOutcome::Unreachable, false),
            (WindowOutcome::FolderGone, false),
        ] {
            let (_dir, mut app) = held_app();
            app.request_window(editor("/a"));
            answer(&mut app, outcome.clone());
            let spawned = said(&app) == ["Editor 'forestui-no-such-editor' not found"];
            assert_eq!(spawned, fallback, "{outcome:?}: {:?}", said(&app));
            assert_eq!(said(&app).len(), 1);
        }
    }

    /// A timeout says "unknown" when a window was asked for and "not opened"
    /// when it was not, and starts nothing by itself.
    #[tokio::test]
    async fn a_timeout_is_not_a_failure() {
        let (_dir, mut app) = held_app();
        app.request_window(terminal("x"));
        answer(&mut app, WindowOutcome::NotOpened(NotOpened::Unknown));
        assert!(said(&app)[0].contains("may still open"));
        app.request_window(terminal("x"));
        answer(&mut app, WindowOutcome::NotOpened(NotOpened::Silent));
        assert!(said(&app)[1].contains("was not opened"));
        app.request_window(terminal("x"));
        answer(&mut app, WindowOutcome::NotOpened(NotOpened::Refused));
        assert_eq!(said(&app)[2], "Failed to create terminal window");
        assert!(app.windows.is_idle(), "nothing was asked again");
    }

    /// The session is shut from the click until tmux answers, however long
    /// that takes and whatever a scan shows meanwhile; then a failure frees it
    /// at once, and an open or a maybe holds it until the live map has it.
    #[tokio::test]
    async fn a_resume_stays_held_until_tmux_answers() {
        for (outcome, held) in [
            (opened("@8", "claude"), true),
            (WindowOutcome::NotOpened(NotOpened::Unknown), true),
            (WindowOutcome::NotOpened(NotOpened::Silent), false),
            (WindowOutcome::NotOpened(NotOpened::Refused), false),
            (WindowOutcome::FolderGone, false),
            (WindowOutcome::AlreadyRunning, false),
        ] {
            let (_dir, mut app) = held_app();
            app.sessions = Some(vec![a_session("one")]);
            app.run_action(Action::ResumeSession(0));
            assert_eq!(app.windows.pending.len(), 1);
            app.run_action(Action::ResumeYolo(0));
            assert_eq!(app.windows.pending.len(), 1, "one Claude per session");
            assert_eq!(said(&app), ["This session is already being opened"]);

            // A scan that shows it says nothing of the window still to come.
            app.handle_event(AppEvent::LiveSessions {
                sessions: Some(vec![a_live_window("one")]),
            });
            assert!(app.resumes.is_opening("one"));
            app.handle_event(AppEvent::LiveSessions {
                sessions: Some(Vec::new()),
            });

            answer(&mut app, outcome.clone());
            assert_eq!(app.resumes.is_opening("one"), held, "{outcome:?}");
            app.handle_event(AppEvent::LiveSessions {
                sessions: Some(vec![a_live_window("one")]),
            });
            assert!(!app.resumes.is_opening("one"), "the live map has it now");
        }
    }

    /// The answer is about the window, not about what is on screen.
    #[tokio::test]
    async fn an_answer_counts_whatever_is_selected_by_then() {
        let (_dir, mut app) = held_app();
        app.handle_key(key(KeyCode::Down));
        let worktree = app.state.selection.worktree_id().expect("a worktree");
        app.handle_key(key(KeyCode::Char('t')));
        app.handle_key(key(KeyCode::Up));
        app.worktrees.begin_removal(worktree);
        app.handle_event(AppEvent::WorktreeRemoveResult {
            worktree_id: worktree,
            outcome: Ok(crate::services::git::RemoveOutcome::Removed),
        });
        assert!(app.state.find_worktree(worktree).is_none());
        app.notifications.clear();
        answer(&mut app, opened("@6", "term"));
        assert_eq!(app.agents.tag("@6"), Some("term"));
        assert_eq!(said(&app), ["Opened terminal in demo"]);
    }

    #[tokio::test]
    async fn going_to_a_closed_tab_says_so() {
        let (_dir, mut app) = held_app();
        let select = WindowRequest::Select {
            window_id: "@7".into(),
            name: "demo:wt".into(),
            announce: false,
        };
        app.request_window(select.clone());
        answer(&mut app, WindowOutcome::Done);
        assert!(app.notifications.is_empty());
        app.request_window(select.clone());
        answer(&mut app, WindowOutcome::NotDone(Failure::Refused));
        app.request_window(select);
        answer(&mut app, WindowOutcome::NotDone(Failure::NoAnswer));
        assert_eq!(
            said(&app),
            ["Window demo:wt is gone", "tmux did not answer"]
        );
    }

    /// What was asked for before the quit still happens; a second quit does
    /// not wait for it.
    #[tokio::test]
    async fn quit_waits_for_the_windows_asked_for() {
        let (_dir, mut app) = held_app();
        app.request_window(terminal("a"));
        app.request_window(terminal("b"));
        app.handle_key(key(KeyCode::Char('q')));
        assert!(!app.should_quit);
        assert!(said(&app)[0].contains("press again to force quit"));
        answer(&mut app, opened("@1", "term"));
        assert!(!app.should_quit, "one more to come");
        answer(&mut app, WindowOutcome::NotOpened(NotOpened::Silent));
        assert!(app.should_quit);

        let (_dir, mut app) = held_app();
        app.request_window(terminal("a"));
        app.handle_key(key(KeyCode::Char('q')));
        app.handle_key(key(KeyCode::Char('q')));
        assert!(app.should_quit);
    }

    /// A removal and a window both hold the quit, in whichever order they end.
    #[tokio::test]
    async fn quit_waits_for_a_window_and_a_removal() {
        let (_dir, mut app) = held_app();
        app.handle_key(key(KeyCode::Down));
        let worktree = app.state.selection.worktree_id().expect("a worktree");
        app.request_window(terminal("a"));
        app.worktrees.begin_removal(worktree);
        app.handle_key(key(KeyCode::Char('q')));
        app.handle_event(AppEvent::WorktreeRemoveResult {
            worktree_id: worktree,
            outcome: Ok(crate::services::git::RemoveOutcome::Removed),
        });
        assert!(!app.should_quit, "the window is still to come");
        answer(&mut app, opened("@1", "term"));
        assert!(app.should_quit);
    }

    /// The folder can go while the request waits for its turn.
    #[test]
    fn a_folder_that_went_opens_nothing() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("gone").to_string_lossy().to_string();
        let request = WindowRequest::Files {
            name: "x".into(),
            path,
        };
        assert_eq!(
            request.perform(&hold_window_scans(), Box::new(|_| {})),
            WindowOutcome::FolderGone
        );
        assert_eq!(
            terminal("x").perform(&hold_window_scans(), Box::new(|_| {})),
            WindowOutcome::NotOpened(NotOpened::Refused),
            "no tmux under test"
        );
    }

    /// However late tmux opens it, the window gets its tag, and a resume stays
    /// shut until then: no second Claude in between.
    #[tokio::test]
    async fn a_late_window_is_still_ours() {
        for (window, held) in [
            (Ok("@9".to_string()), true),
            (Err(Failure::NoAnswer), true),
            (Err(Failure::Refused), false),
        ] {
            let (_dir, mut app) = held_app();
            app.sessions = Some(vec![a_session("one")]);
            app.run_action(Action::ResumeYolo(0));
            let request = app.windows.pending[0].clone();
            answer(&mut app, WindowOutcome::NotOpened(NotOpened::Overdue));
            assert!(said(&app)[0].contains("may still open"));
            // Not even a scan that shows the session frees it.
            app.handle_event(AppEvent::LiveSessions {
                sessions: Some(vec![a_live_window("one")]),
            });
            assert!(app.resumes.is_opening("one"));
            app.handle_event(AppEvent::WindowLate {
                request,
                window: window.clone(),
            });
            assert_eq!(app.resumes.is_opening("one"), held, "{window:?}");
            assert_eq!(
                app.agents.tag("@9"),
                window.is_ok().then_some("yolo"),
                "tagged with its button"
            );
        }
    }

    /// The one line that asks for something survives the failures behind it.
    #[tokio::test]
    async fn windows_that_failed_together_are_one_line() {
        let (_dir, mut app) = held_app();
        for _ in 0..6 {
            app.request_window(terminal("x"));
        }
        answer(&mut app, WindowOutcome::NotOpened(NotOpened::Overdue));
        for _ in 0..5 {
            answer(&mut app, WindowOutcome::NotOpened(NotOpened::Silent));
        }
        assert_eq!(said(&app).len(), 2);
        assert!(said(&app)[0].contains("may still open"));
        assert_eq!(
            said(&app)[1],
            "tmux did not answer, so those windows were not opened"
        );
    }

    /// A resume whose check still runs was asked for before the quit too.
    #[tokio::test]
    async fn quit_waits_for_a_resume_being_checked() {
        let (_dir, mut app) = held_app();
        let check = crate::event::ResumeCheck {
            found: Some(None),
            home: "/tmp".into(),
            session_id: "one".into(),
            yolo: false,
            custom_button: None,
            seed: None,
        };
        app.resumes.begin_check("one");
        app.handle_key(key(KeyCode::Char('q')));
        assert!(!app.should_quit);
        app.handle_event(AppEvent::ResumeChecked(Box::new(check.clone())));
        assert!(!app.should_quit, "its window is next");
        answer(&mut app, opened("@1", "claude"));
        assert!(app.should_quit);

        // A check that starts nothing lets the quit go on.
        let (_dir, mut app) = held_app();
        app.resumes.begin_check("one");
        app.handle_key(key(KeyCode::Char('q')));
        app.handle_event(AppEvent::ResumeChecked(Box::new(
            crate::event::ResumeCheck {
                found: None,
                ..check
            },
        )));
        assert!(app.should_quit);
    }

    /// Another forestui can delete a custom button between the click on it and
    /// the window: what starts is the button that was clicked, not the one
    /// that took its place in the list.
    #[tokio::test]
    async fn a_custom_button_starts_its_own_command_whatever_the_list_says_now() {
        use crate::app::DetailItem;
        use crate::models::CustomClaudeButton;
        let button = |name: &str| CustomClaudeButton {
            label: name.into(),
            prefix: name.into(),
            command: format!("claude --model {name}"),
        };
        let (_dir, mut app) = held_app();
        app.sessions = Some(vec![a_session("one"), a_session("two")]);
        app.settings.custom_buttons = vec![button("safe"), button("danger")];
        let first_of = |app: &App, wanted: fn(&Action) -> bool| {
            app.detail_items()
                .into_iter()
                .find_map(|item| match item {
                    DetailItem::Action(action) if wanted(&action) => Some(action),
                    _ => None,
                })
                .expect("the button is on the pane")
        };
        let new = first_of(&app, |a| matches!(a, Action::ClaudeCustom(_)));
        let resume = first_of(&app, |a| matches!(a, Action::ResumeCustom { .. }));

        app.settings.custom_buttons.remove(0);
        // Clicked on the frame from before the change, and a resume whose
        // check was still running when it came.
        app.run_action(new);
        app.run_action(resume);
        app.resumes.begin_check("two");
        app.handle_event(AppEvent::ResumeChecked(Box::new(
            crate::event::ResumeCheck {
                found: Some(None),
                home: "/tmp".into(),
                session_id: "two".into(),
                yolo: false,
                custom_button: Some(button("safe")),
                seed: None,
            },
        )));

        let started: Vec<_> = app
            .windows
            .pending
            .iter()
            .map(|request| match request {
                WindowRequest::Claude(claude) => (
                    claude.resume.as_deref(),
                    claude.custom.as_ref().map(|b| b.command.as_str()),
                ),
                other => panic!("not a Claude: {other:?}"),
            })
            .collect();
        let safe = Some("claude --model safe");
        assert_eq!(
            started,
            [(None, safe), (Some("one"), safe), (Some("two"), safe)]
        );
    }

    /// A transcript is not deleted under a Claude that is about to start.
    #[tokio::test]
    async fn a_session_being_resumed_cannot_be_deleted() {
        let (_dir, mut app) = held_app();
        app.sessions = Some(vec![a_session("one")]);
        app.run_action(Action::DeleteSession(0));
        assert_eq!(app.modals.len(), 1);
        let confirmed = app.modals.pop();
        app.run_action(Action::ResumeSession(0));
        app.run_action(Action::DeleteSession(0));
        assert!(app.modals.is_empty());
        assert_eq!(said(&app), ["This session is already being opened"]);

        // Nor when the dialog was up first.
        app.notifications.clear();
        app.modals.push(confirmed.unwrap());
        app.handle_key(key(KeyCode::Char('y')));
        assert_eq!(said(&app), ["This session is already being opened"]);
    }
}
