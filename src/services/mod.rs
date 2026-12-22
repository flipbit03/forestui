//! External-system services: git, tmux, GitHub CLI, Claude Code sessions, settings.

pub mod claude_cli;
pub mod claude_plugin;
pub mod claude_session;
pub mod config_file;
pub mod git;
pub mod github;
pub mod live;
pub mod live_state;
pub mod pid_watch;
pub mod settings;
pub mod tmux;
pub mod tmux_control;
pub mod tmux_status;
pub mod tmux_view;
pub mod watch_plan;
pub mod windows;
