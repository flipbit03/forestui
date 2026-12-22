//! What a user can ask of tmux windows — open one, go to one, rename one — and
//! what came of it. Plain data on both sides: `app/windows.rs` runs requests
//! one after another, away from the main loop, and folds the outcomes.

use crate::models::CustomClaudeButton;
use crate::services::live;
use crate::services::tmux::{self, ClaudeLaunch, EditorWindow, Late, NotOpened, WindowKind};
use crate::services::tmux_control::Failure;

#[derive(Debug, Clone, PartialEq)]
pub enum WindowRequest {
    /// The TUI editor for a folder: its open window, or a new one.
    Editor {
        name: String,
        path: String,
        editor: String,
    },
    Terminal {
        name: String,
        path: String,
    },
    Files {
        name: String,
        path: String,
    },
    Claude(ClaudeRequest),
    /// Go to a window. `announce` says so when it worked.
    Select {
        window_id: String,
        name: String,
        announce: bool,
    },
    /// Rename the window a live session runs in; the title-sync plugin
    /// carries the name into the session.
    Rename {
        window_id: String,
        name: String,
    },
}

/// A Claude to start, fresh or resumed.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct ClaudeRequest {
    pub name: String,
    pub path: String,
    pub resume: Option<String>,
    pub yolo: bool,
    pub custom: Option<CustomClaudeButton>,
    pub remote_control: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum WindowOutcome {
    /// A window opened: its id, and the name and tag it got.
    Opened {
        window_id: String,
        name: String,
        tag: String,
    },
    /// The editor's window was already open and is selected now.
    Reused,
    /// The editor's window is open but could not be selected. Never a reason
    /// to start a second editor on the same files.
    Unreachable,
    /// The folder was gone by the time its turn came: tmux would have opened
    /// the window in the home folder and said nothing.
    FolderGone,
    /// The session to resume runs somewhere by now. A second Claude would fork
    /// the conversation.
    AlreadyRunning,
    NotOpened(NotOpened),
    /// A select or a rename was done.
    Done,
    /// A select or a rename was not done: there is no such window, or tmux
    /// did not answer.
    NotDone(Failure),
}

impl WindowOutcome {
    /// Whether tmux left it without an answer.
    pub fn is_unanswered(&self) -> bool {
        matches!(
            self,
            Self::NotOpened(NotOpened::Silent | NotOpened::Overdue | NotOpened::Unknown)
                | Self::NotDone(Failure::NoAnswer)
        )
    }
}

impl ClaudeRequest {
    fn launch(&self) -> ClaudeLaunch<'_> {
        ClaudeLaunch {
            resume_session_id: self.resume.as_deref(),
            yolo: self.yolo,
            custom_command: self.custom.as_ref().map(|b| b.command.as_str()),
            custom_prefix: self.custom.as_ref().map(|b| b.prefix.as_str()),
            remote_control: self.remote_control,
        }
    }
}

impl WindowRequest {
    /// Where the window opens, for a request that opens one.
    pub fn folder(&self) -> Option<&str> {
        match self {
            Self::Editor { path, .. }
            | Self::Terminal { path, .. }
            | Self::Files { path, .. }
            | Self::Claude(ClaudeRequest { path, .. }) => Some(path),
            Self::Select { .. } | Self::Rename { .. } => None,
        }
    }

    /// The tag of the window it opens.
    pub fn tag(&self) -> &str {
        match self {
            Self::Editor { .. } => WindowKind::Edit.as_str(),
            Self::Terminal { .. } => WindowKind::Term.as_str(),
            Self::Files { .. } => WindowKind::Files.as_str(),
            Self::Claude(request) => request.launch().tag(),
            Self::Select { .. } | Self::Rename { .. } => "",
        }
    }

    /// The session it resumes, if it does.
    pub fn resumes(&self) -> Option<&str> {
        match self {
            Self::Claude(request) => request.resume.as_deref(),
            _ => None,
        }
    }

    /// What it comes to without an answer: `begun` if it may have been done.
    pub fn unanswered(&self, begun: bool) -> WindowOutcome {
        match self.folder() {
            Some(_) if begun => WindowOutcome::NotOpened(NotOpened::Unknown),
            Some(_) => WindowOutcome::NotOpened(NotOpened::Silent),
            None => WindowOutcome::NotDone(Failure::NoAnswer),
        }
    }

    /// Carry the request out. Blocks until tmux has answered or has been given
    /// up on, so never on the main loop. `late` is called if and only if this
    /// comes to [`NotOpened::Overdue`]. `scans` keeps live scans from listing
    /// the window before the caller has said what it is.
    pub fn perform(&self, scans: &live::ScansHeld, late: Late) -> WindowOutcome {
        if let Some(folder) = self.folder()
            && !crate::util::path_exists(folder)
        {
            return WindowOutcome::FolderGone;
        }
        // Checked before it was asked for, but its turn may have taken a while.
        // (Not under test: the check reads this machine's real sessions.)
        if !cfg!(test)
            && let Some(id) = self.resumes()
        {
            match live::session_place_while_held(id, scans) {
                Some(None) => {}
                Some(Some(_)) => return WindowOutcome::AlreadyRunning,
                // It could not be told, so nothing is started.
                None => return self.unanswered(false),
            }
        }
        let opened = |result: Result<(String, String), NotOpened>| match result {
            Ok((window_id, name)) => WindowOutcome::Opened {
                window_id,
                name,
                tag: self.tag().to_string(),
            },
            Err(why) => WindowOutcome::NotOpened(why),
        };
        let done = |result: Result<(), Failure>| match result {
            Ok(()) => WindowOutcome::Done,
            Err(why) => WindowOutcome::NotDone(why),
        };
        match self {
            Self::Editor { name, path, editor } => {
                match tmux::create_editor_window(name, path, editor, late) {
                    Ok(EditorWindow::Opened(id, name)) => opened(Ok((id, name))),
                    Ok(EditorWindow::Reused) => WindowOutcome::Reused,
                    Ok(EditorWindow::Unreachable) => WindowOutcome::Unreachable,
                    Err(why) => WindowOutcome::NotOpened(why),
                }
            }
            Self::Terminal { name, path } => opened(tmux::create_shell_window(name, path, late)),
            Self::Files { name, path } => opened(tmux::create_mc_window(name, path, late)),
            Self::Claude(request) => opened(tmux::create_claude_window(
                &request.name,
                &request.path,
                request.launch(),
                late,
            )),
            Self::Select { window_id, .. } => done(tmux::select_window(window_id)),
            Self::Rename { window_id, name } => done(tmux::rename_window_by_id(window_id, name)),
        }
    }
}
