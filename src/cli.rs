//! Command-line interface and the tmux bootstrap.
//!
//! forestui runs inside tmux. When started outside one it re-executes itself
//! through `tmux`, creating or joining a session named after the forest folder.

use crate::version::VERSION;
use clap::{Parser, ValueEnum};
use std::path::{Path, PathBuf};

#[derive(Parser, Debug)]
#[command(
    name = "forestui",
    version = VERSION,
    about = "forestui - Git Worktree Manager",
    long_about = "forestui - Git Worktree Manager\n\n\
                  A terminal UI for managing Git worktrees, inspired by forest for macOS.\n\n\
                  FOREST_PATH: Optional path to forest directory (default: ~/forest)"
)]
pub struct Args {
    /// Path to the forest directory (default: ~/forest)
    pub forest_path: Option<String>,

    /// Skip the startup update check. forestui otherwise keeps itself current
    /// in the background once the UI is up.
    #[arg(long = "no-self-update")]
    pub no_self_update: bool,

    /// Accepted and ignored: currently a no-op
    #[arg(long = "debug")]
    pub debug_mode: bool,

    /// Dev mode: use a timestamped window name (forestui-dev-HHMM)
    #[arg(long = "dev")]
    pub dev_mode: bool,

    /// Stop asking the terminal to report pointer movement (`?1003h`).
    ///
    /// Controls stop lighting up under the pointer; clicks, the wheel and
    /// drags still work. The escape hatch for tmux users: while forestui's
    /// pane is active, a pointer move that lands between the prefix key and
    /// the next key cancels the tmux command (issue #51).
    #[arg(long = "no-hover")]
    pub no_hover: bool,

    /// Stop asking for focus reporting, and leave tmux's `focus-events` alone.
    ///
    /// forestui no longer refreshes sessions and worktrees the moment you
    /// come back to its window — folder changes, switching back to its tmux
    /// window and `r` still do. `focus-events`
    /// is a *server* option, so turning it on reaches every window on that
    /// tmux server, where each focus change becomes an input event that can
    /// cancel a pending prefix (issue #51).
    #[arg(long = "no-focus-events")]
    pub no_focus_events: bool,

    /// Manage the Claude Code integration plugin: it names each session after
    /// its tmux window and reports where every session is running. Reports
    /// what it would touch and exits without starting the UI, so the install
    /// can be inspected before it happens.
    #[arg(long = "claude-plugin", value_name = "ACTION")]
    pub claude_plugin: Option<ClaudePluginAction>,
}

#[derive(ValueEnum, Clone, Copy, Debug, PartialEq, Eq)]
pub enum ClaudePluginAction {
    Status,
    Install,
    Uninstall,
}

impl Args {
    /// Which optional terminal input modes these arguments ask for.
    ///
    /// Lives here rather than in `main` so a swapped pair is a failing test
    /// rather than a flag that silently turns off the other feature.
    pub fn input_modes(&self) -> crate::terminal::InputModes {
        crate::terminal::InputModes {
            hover: !self.no_hover,
            focus: !self.no_focus_events,
        }
    }
}

/// tmux window name for this instance.
pub fn window_name(dev_mode: bool) -> String {
    if dev_mode {
        let hhmm = chrono::Local::now().format("%H%M");
        format!("forestui-dev-{hhmm}")
    } else {
        "forestui".to_string()
    }
}

/// Is this window name one of ours?
pub fn is_forestui_window(name: &str) -> bool {
    name == "forestui" || name.starts_with("forestui-dev-")
}

/// Whether a `#{window_name}\t#{@forestui_kind}` listing holds forestui's own
/// window. The name alone is not enough: windows forestui opens are named
/// after a worktree, and a repository called `forestui` opened at its root
/// gives a window called exactly that — stamped with a kind, which
/// forestui's own window never is.
fn lists_forestui_window(listing: &str) -> bool {
    listing.lines().any(|line| {
        let (name, kind) = line.split_once('\t').unwrap_or((line, ""));
        kind.is_empty() && is_forestui_window(name)
    })
}

/// tmux session name for a forest path.
pub fn session_name(forest_path: Option<&str>) -> String {
    let folder = match forest_path {
        Some(path) => crate::util::expand_and_resolve(path)
            .file_name()
            .map(|n| n.to_string_lossy().to_string())
            .unwrap_or_else(|| "forest".to_string()),
        None => "forest".to_string(),
    };
    format!("forestui-{}", crate::util::slugify(&folder))
}

/// Rebuild this invocation as a command line tmux can run.
///
/// Every flag that affects the UI must be carried here, or the tmux re-exec
/// silently drops it. One-shot actions (`--claude-plugin`) must not be, or the
/// re-exec would run them again.
///
/// Uses the real executable path rather than the bare name `forestui`, so a
/// binary that is not on `PATH` — a `cargo run` build, a checked-out release —
/// re-executes itself rather than a different copy.
fn self_command(args: &Args, program: &Path) -> String {
    let mut parts = vec![shell_quote(&program.to_string_lossy())];
    if args.debug_mode {
        parts.push("--debug".into());
    }
    if args.no_self_update {
        parts.push("--no-self-update".into());
    }
    if args.dev_mode {
        parts.push("--dev".into());
    }
    if args.no_hover {
        parts.push("--no-hover".into());
    }
    if args.no_focus_events {
        parts.push("--no-focus-events".into());
    }
    if let Some(path) = &args.forest_path {
        parts.push(shell_quote(path));
    }
    parts.join(" ")
}

/// Quote a value for a POSIX shell.
pub fn shell_quote(value: &str) -> String {
    shlex::try_quote(value)
        .map(|c| c.into_owned())
        .unwrap_or_else(|_| value.to_string())
}

fn tmux_output(args: &[&str]) -> Option<std::process::Output> {
    std::process::Command::new("tmux").args(args).output().ok()
}

/// Ensure forestui is running inside tmux, re-executing into it when it is not.
///
/// This never returns when it re-executes.
pub fn ensure_tmux(args: &Args) -> anyhow::Result<()> {
    if std::env::var("TMUX").is_ok_and(|v| !v.is_empty()) {
        return Ok(());
    }

    if which_tmux().is_none() {
        eprintln!("Error: forestui requires tmux to be installed.");
        eprintln!();
        eprintln!("Install tmux:");
        eprintln!("  macOS:  brew install tmux");
        eprintln!("  Ubuntu: sudo apt install tmux");
        eprintln!("  Fedora: sudo dnf install tmux");
        std::process::exit(1);
    }

    let session = session_name(args.forest_path.as_deref());
    let program = std::env::current_exe().unwrap_or_else(|_| PathBuf::from("forestui"));
    let command = self_command(args, &program);

    let target = format!("={session}");
    let session_exists = tmux_output(&["has-session", "-t", &target])
        .map(|o| o.status.success())
        .unwrap_or(false);

    if !session_exists {
        // No session: create it detached so the server is live, tell that
        // server the terminal is truecolor, then attach. Creating detached
        // first is deliberate — `set-option` before any session exists lands
        // on a transient empty server that tmux tears down, losing the
        // setting (which is why forestui's own themes rendered as flat grey).
        let _ = tmux_output(&["new-session", "-d", "-s", &session, &command]);
        enable_truecolor();
        exec_tmux(&["attach-session", "-t", &session]);
    }

    // The session is alive but forestui may have been killed inside it.
    let format = format!(
        "#{{window_name}}\t#{{{}}}",
        crate::services::tmux_status::KIND
    );
    let windows = tmux_output(&["list-windows", "-t", &target, "-F", &format])
        .map(|o| String::from_utf8_lossy(&o.stdout).to_string())
        .unwrap_or_default();
    if !lists_forestui_window(&windows) {
        let _ = tmux_output(&[
            "new-window",
            "-t",
            &target,
            "-n",
            &window_name(args.dev_mode),
            &command,
        ]);
    }

    // A grouped session per terminal: each client navigates windows
    // independently while sharing the same window list.
    let grouped = format!("{session}-{}", std::process::id());
    let grouped_ok = tmux_output(&["new-session", "-d", "-s", &grouped, "-t", &target])
        .map(|o| o.status.success())
        .unwrap_or(false);
    if !grouped_ok {
        exec_tmux(&["attach-session", "-t", &session]);
    }

    // Set destroy-unattached only once a client has attached — setting it on a
    // detached session destroys it immediately. keep-last spares the last
    // session in the group.
    let _ = tmux_output(&[
        "set-hook",
        "-t",
        &grouped,
        "client-attached",
        "set-option destroy-unattached keep-last",
    ]);

    // Show the base session name in the status bar rather than the PID-suffixed
    // internal name.
    if let Some(output) = tmux_output(&["show-options", "-gv", "status-left"])
        && output.status.success()
    {
        let raw = String::from_utf8_lossy(&output.stdout);
        let status_left = raw.trim_end_matches('\n').replace("#S", &session);
        if !status_left.is_empty() {
            let _ = tmux_output(&["set-option", "-t", &grouped, "status-left", &status_left]);
        }
    }

    exec_tmux(&["attach-session", "-t", &grouped]);
}

/// Tell tmux the client terminal is truecolor so it stops downsampling
/// forestui's 24-bit theme colours to the 256-colour palette. These are server
/// options, appended so a user's own are preserved, and only where missing:
/// the server outlives forestui, and each start would add another. They stay
/// when forestui exits, on purpose: its tabs outlive it too. Must
/// run against a live server (a session already created) — tmux discards
/// options set on the empty transient server it spins up when none exists. The
/// `Tc` override covers tmux < 3.2, which predates `terminal-features`.
fn enable_truecolor() {
    for (option, capability) in [("terminal-features", "RGB"), ("terminal-overrides", "Tc")] {
        // An option this tmux does not have cannot be set either.
        let Some(output) = tmux_output(&["show-options", "-sv", option]) else {
            continue;
        };
        if output.status.success()
            && !every_terminal_has(&String::from_utf8_lossy(&output.stdout), capability)
        {
            let entry = format!(",*:{capability}");
            let _ = tmux_output(&["set-option", "-as", option, &entry]);
        }
    }
}

/// Whether a listing of one of those options, an entry per line, already gives
/// every terminal this capability: `*:RGB`, or `*:RGB:title`.
fn every_terminal_has(listing: &str, capability: &str) -> bool {
    listing.lines().any(|entry| {
        let mut parts = entry.trim().trim_matches('"').split(':');
        parts.next() == Some("*") && parts.any(|part| part == capability)
    })
}

fn which_tmux() -> Option<PathBuf> {
    let path = std::env::var_os("PATH")?;
    std::env::split_paths(&path)
        .map(|dir| dir.join("tmux"))
        .find(|candidate| candidate.is_file())
}

/// Replace this process with tmux. Never returns on success.
fn exec_tmux(args: &[&str]) -> ! {
    // Falling back to spawn+wait keeps behaviour sane on platforms without exec.
    let status = std::process::Command::new("tmux").args(args).status();
    match status {
        Ok(status) => std::process::exit(status.code().unwrap_or(0)),
        Err(error) => {
            eprintln!("Error: failed to run tmux: {error}");
            std::process::exit(1);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn window_names() {
        assert_eq!(window_name(false), "forestui");
        assert!(window_name(true).starts_with("forestui-dev-"));
        assert!(is_forestui_window("forestui"));
        assert!(is_forestui_window("forestui-dev-0930"));
        assert!(!is_forestui_window("claude:demo"));
    }

    /// A window forestui opened for a repository called `forestui` carries
    /// the same name as forestui's own window, and a kind — which tells the
    /// two apart, so a relaunch still starts forestui.
    #[test]
    fn a_repository_called_forestui_is_not_forestui() {
        assert!(lists_forestui_window("forestui\t\n"));
        assert!(lists_forestui_window("forestui-dev-0930\t\n"));
        assert!(lists_forestui_window("forestui"), "no kind field at all");
        assert!(!lists_forestui_window("forestui\tterm\nforestui\tclaude\n"));
        assert!(lists_forestui_window("forestui\tterm\nforestui\t\n"));
        assert!(!lists_forestui_window(""));
    }

    #[test]
    fn true_color_is_added_only_where_it_is_missing() {
        let tmux = "xterm*:clipboard:ccolour:cstyle:focus:title\nscreen*:title\n";
        assert!(!every_terminal_has(tmux, "RGB"));
        assert!(!every_terminal_has("", "RGB"));
        // One terminal having it says nothing of the others.
        assert!(!every_terminal_has("xterm-256color:RGB\n", "RGB"));
        assert!(every_terminal_has(&format!("{tmux}*:RGB\n"), "RGB"));
        assert!(every_terminal_has("linux*:AX@\n*:smcup@:Tc\n", "Tc"));
    }

    #[test]
    fn session_names_follow_the_forest_folder() {
        assert_eq!(session_name(None), "forestui-forest");
        assert_eq!(session_name(Some("/tmp/My Work")), "forestui-my-work");
    }

    #[test]
    fn self_command_quotes_and_carries_flags() {
        let args = Args {
            forest_path: Some("/tmp/my forest".into()),
            no_self_update: true,
            debug_mode: false,
            dev_mode: true,
            no_hover: true,
            no_focus_events: false,
            claude_plugin: None,
        };
        let command = self_command(&args, Path::new("/usr/local/bin/forestui"));
        assert!(command.starts_with("/usr/local/bin/forestui"));
        assert!(command.contains("--no-self-update"));
        assert!(command.contains("--dev"));
        assert!(
            command.contains("--no-hover"),
            "a flag the re-exec drops is a flag that does nothing"
        );
        assert!(!command.contains("--no-focus-events"));
        assert!(!command.contains("--debug"));
        assert!(command.contains("'/tmp/my forest'"));
    }

    /// `--claude-plugin` reports and exits before anything re-executes into
    /// tmux. Carrying it through would hand the new process the same one-shot
    /// action, which exits and re-executes again — a loop that never draws a UI.
    /// Each flag takes away exactly its own mode. They are near-identical
    /// booleans one negation apart, so a swap would leave `--no-hover` quietly
    /// turning off focus reporting instead.
    #[test]
    fn each_flag_declines_only_its_own_mode() {
        let args = |no_hover, no_focus_events| Args {
            forest_path: None,
            no_self_update: false,
            debug_mode: false,
            dev_mode: false,
            no_hover,
            no_focus_events,
            claude_plugin: None,
        };

        assert_eq!(
            args(false, false).input_modes(),
            crate::terminal::InputModes::default()
        );
        assert_eq!(
            args(true, false).input_modes(),
            crate::terminal::InputModes {
                hover: false,
                focus: true
            }
        );
        assert_eq!(
            args(false, true).input_modes(),
            crate::terminal::InputModes {
                hover: true,
                focus: false
            }
        );
    }

    #[test]
    fn a_one_shot_action_is_not_carried_into_the_re_exec() {
        let args = Args {
            forest_path: None,
            no_self_update: false,
            debug_mode: false,
            dev_mode: false,
            no_hover: false,
            no_focus_events: false,
            claude_plugin: Some(ClaudePluginAction::Install),
        };
        let command = self_command(&args, Path::new("/usr/local/bin/forestui"));
        assert!(
            !command.contains("claude-plugin"),
            "the re-exec would run the action again: {command}"
        );
    }

    #[test]
    fn self_command_quotes_paths_with_spaces_in_the_program() {
        let args = Args {
            forest_path: None,
            no_self_update: false,
            debug_mode: false,
            dev_mode: false,
            no_hover: false,
            no_focus_events: false,
            claude_plugin: None,
        };
        let command = self_command(&args, Path::new("/tmp/my dir/forestui"));
        assert_eq!(command, "'/tmp/my dir/forestui'");
    }
}
