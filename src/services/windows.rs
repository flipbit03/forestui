//! What a user can ask of tmux windows — open one, go to one, rename one — and
//! what came of it. Plain data on both sides: `app/windows.rs` runs requests
//! one after another, away from the main loop, and folds the outcomes.

use crate::models::CustomClaudeButton;
use crate::services::tmux::{self, ClaudeLaunch, EditorWindow, NotOpened, WindowKind};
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
            Self::NotOpened(NotOpened::Silent | NotOpened::Unknown)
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

    /// What it comes to without an answer: `begun` if it may have been done.
    pub fn unanswered(&self, begun: bool) -> WindowOutcome {
        match self.folder() {
            Some(_) if begun => WindowOutcome::NotOpened(NotOpened::Unknown),
            Some(_) => WindowOutcome::NotOpened(NotOpened::Silent),
            None => WindowOutcome::NotDone(Failure::NoAnswer),
        }
    }

    /// Carry the request out. Blocks until tmux has answered every call, so
    /// never on the main loop.
    pub fn perform(&self) -> WindowOutcome {
        if let Some(folder) = self.folder()
            && !crate::util::path_exists(folder)
        {
            return WindowOutcome::FolderGone;
        }
        let opened = |result: Result<(String, String), NotOpened>, tag: &str| match result {
            Ok((window_id, name)) => WindowOutcome::Opened {
                window_id,
                name,
                tag: tag.to_string(),
            },
            Err(why) => WindowOutcome::NotOpened(why),
        };
        let done = |result: Result<(), Failure>| match result {
            Ok(()) => WindowOutcome::Done,
            Err(why) => WindowOutcome::NotDone(why),
        };
        match self {
            Self::Editor { name, path, editor } => {
                match tmux::create_editor_window(name, path, editor) {
                    Ok(EditorWindow::Opened(id, name)) => {
                        opened(Ok((id, name)), WindowKind::Edit.as_str())
                    }
                    Ok(EditorWindow::Reused) => WindowOutcome::Reused,
                    Ok(EditorWindow::Unreachable) => WindowOutcome::Unreachable,
                    Err(why) => WindowOutcome::NotOpened(why),
                }
            }
            Self::Terminal { name, path } => opened(
                tmux::create_shell_window(name, path),
                WindowKind::Term.as_str(),
            ),
            Self::Files { name, path } => opened(
                tmux::create_mc_window(name, path),
                WindowKind::Files.as_str(),
            ),
            Self::Claude(request) => {
                let launch = request.launch();
                opened(
                    tmux::create_claude_window(&request.name, &request.path, launch),
                    launch.tag(),
                )
            }
            Self::Select { window_id, .. } => done(tmux::select_window(window_id)),
            Self::Rename { window_id, name } => done(tmux::rename_window_by_id(window_id, name)),
        }
    }
}
