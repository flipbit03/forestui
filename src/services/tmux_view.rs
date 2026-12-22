//! Who is looking at what: which terminals show forestui's tmux sessions, and
//! which window each one shows.

use super::tmux_control;
use std::collections::{HashMap, HashSet};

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

/// Ask tmux who is looking at what. Blocking; run off the loop.
pub fn read_view(pane: &str) -> TmuxView {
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
}
