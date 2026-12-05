//! What the agent status looks like in tmux, as tmux commands.
//!
//! Pure string building, kept apart from the app so every byte forestui hands
//! tmux can be tested. The app decides *what* each window shows
//! (`agent_status`); this module says *how*:
//!
//! - **Tab icons.** Each Claude window gets a copy of the user's own
//!   `window-status-format` / `window-status-current-format` with one
//!   reference injected before the window name: `#{@forestui_icon}` (coloured)
//!   for inactive tabs, `#{@forestui_glyph}` (plain, in the tab's own colour)
//!   for the active one — a coloured glyph on the active tab's background is
//!   unreadable. forestui then only ever changes those two window options.
//! - **Title line.** `pane-border-status top` with a format of the same icon
//!   followed by Claude's own pane title, verbatim.
//! - **Outer tab.** A session option `@forestui_outer` carries the prefix the
//!   outer terminal's title shows, through `set-titles-string`.
//!
//! The coloured icon wraps itself in `#[push-default]` / `#[pop-default]`: it
//! stores whatever style the user's format had at that point as the default,
//! colours the glyph, and resets to that default — so the window name after
//! it keeps the user's own colours. Verified on tmux 3.4.

use crate::agent_status::Indicator;

/// The window options forestui owns on a Claude window. Every one of them is
/// removed when the window stops being managed.
pub const ICON: &str = "@forestui_icon";
pub const GLYPH: &str = "@forestui_glyph";
/// Marks a window as carrying forestui's formats, so a run that starts after
/// a crash can find and clean what the crashed run left.
pub const MANAGED: &str = "@forestui_managed";
/// A done/error the user has not looked at yet. Outlives forestui restarts on
/// purpose — it is the one piece of state a restart must not lose — and dies
/// with the window.
pub const UNSEEN: &str = "@forestui_unseen";
/// Session option: the outer terminal title's prefix.
pub const OUTER: &str = "@forestui_outer";

/// The window options a managed window carries a value for.
const WINDOW_FORMATS: [&str; 2] = ["window-status-format", "window-status-current-format"];
const TITLE_LINE: [&str; 2] = ["pane-border-status", "pane-border-format"];

/// Insert `reference` before the window name in a status format. The name is
/// `#W` or `#{window_name}`; a `##` is an escaped `#` and never a name. A
/// format that never names the window gets the icon at the front.
pub fn inject(format: &str, reference: &str) -> String {
    let bytes = format.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'#' {
            match bytes.get(i + 1) {
                Some(b'#') => {
                    i += 2;
                    continue;
                }
                Some(b'W') => return splice(format, i, reference),
                Some(b'{') if format[i..].starts_with("#{window_name}") => {
                    return splice(format, i, reference);
                }
                _ => {}
            }
        }
        i += 1;
    }
    format!("{reference}{format}")
}

fn splice(format: &str, at: usize, reference: &str) -> String {
    format!("{}{reference}{}", &format[..at], &format[at..])
}

/// The tmux colour each indicator is drawn in on an inactive tab and in the
/// title line.
fn colour(indicator: Indicator) -> &'static str {
    match indicator {
        Indicator::Working => crate::theme::TMUX_WORKING,
        Indicator::Permission | Indicator::Question | Indicator::Error => {
            crate::theme::TMUX_ATTENTION
        }
        Indicator::Done => crate::theme::TMUX_DONE,
    }
}

/// The coloured icon, trailing space included, or nothing at all.
pub fn icon_value(indicator: Option<Indicator>, glyph: &str) -> String {
    match indicator {
        Some(indicator) => format!(
            "#[push-default]#[fg={}]{glyph}#[default]#[pop-default] ",
            colour(indicator)
        ),
        None => String::new(),
    }
}

/// The plain glyph for the active tab, trailing space included.
pub fn glyph_value(indicator: Option<Indicator>, glyph: &str) -> String {
    match indicator {
        Some(_) => format!("{glyph} "),
        None => String::new(),
    }
}

/// The title line's format: the icon, then Claude's own pane title verbatim.
pub const TITLE_LINE_FORMAT: &str = " #{@forestui_icon}#{pane_title} ";

/// The outer terminal title: the prefix, then the forest's session name — a
/// grouped session's group is the base name the user knows, not the
/// pid-suffixed name of their terminal's session.
pub const OUTER_TITLE_FORMAT: &str =
    "#{@forestui_outer}#{?session_grouped,#{session_group},#{session_name}}";

/// The argument lists that make `window` carry forestui's formats, built from
/// the user's own global formats.
pub fn manage(window: &str, base: &(String, String)) -> Vec<Vec<String>> {
    vec![
        set_window(
            window,
            WINDOW_FORMATS[0],
            &inject(&base.0, "#{@forestui_icon}"),
        ),
        set_window(
            window,
            WINDOW_FORMATS[1],
            &inject(&base.1, "#{@forestui_glyph}"),
        ),
        set_window(window, MANAGED, "1"),
    ]
}

/// The argument lists that turn the title line on or off for `window`.
pub fn title_line(window: &str, on: bool) -> Vec<Vec<String>> {
    if on {
        vec![
            set_window(window, TITLE_LINE[0], "top"),
            set_window(window, TITLE_LINE[1], TITLE_LINE_FORMAT),
        ]
    } else {
        TITLE_LINE.iter().map(|o| unset_window(window, o)).collect()
    }
}

/// The argument lists that hand `window` back to the user's own settings.
/// `keep_unseen` is for forestui's own exit: the flag is what lets the next
/// run show a tick the user has not looked at yet.
pub fn unmanage(window: &str, keep_unseen: bool) -> Vec<Vec<String>> {
    let mut options: Vec<&str> = WINDOW_FORMATS
        .iter()
        .chain(TITLE_LINE.iter())
        .copied()
        .chain([ICON, GLYPH, MANAGED])
        .collect();
    if !keep_unseen {
        options.push(UNSEEN);
    }
    options.iter().map(|o| unset_window(window, o)).collect()
}

/// Set (or, for an empty value, remove) one of forestui's window options.
pub fn set_or_unset(window: &str, option: &str, value: &str) -> Vec<String> {
    if value.is_empty() {
        unset_window(window, option)
    } else {
        set_window(window, option, value)
    }
}

pub fn set_window(window: &str, option: &str, value: &str) -> Vec<String> {
    ["set-option", "-w", "-t", window, option, value]
        .map(String::from)
        .to_vec()
}

pub fn unset_window(window: &str, option: &str) -> Vec<String> {
    ["set-option", "-wu", "-t", window, option]
        .map(String::from)
        .to_vec()
}

/// The word persisted for an unseen flag, and back.
pub fn unseen_word(flag: Indicator) -> &'static str {
    match flag {
        Indicator::Error => "error",
        _ => "done",
    }
}

pub fn unseen_from_word(word: &str) -> Option<Indicator> {
    match word.trim() {
        "done" => Some(Indicator::Done),
        "error" => Some(Indicator::Error),
        _ => None,
    }
}

/// The ConEmu progress state (OSC 9;4) for the outer terminal tab, from the
/// most urgent indicator: indeterminate while anything works, the paused /
/// warning look while something waits on the user, error on an error, and
/// cleared otherwise. `(state, progress)`.
pub fn progress(most_urgent: Option<Indicator>) -> (u8, u8) {
    match most_urgent {
        Some(Indicator::Permission | Indicator::Question) => (4, 100),
        Some(Indicator::Error) => (2, 100),
        Some(Indicator::Working) => (3, 0),
        Some(Indicator::Done) | None => (0, 0),
    }
}

/// The OSC 9;4 sequence wrapped for tmux passthrough, so tmux forwards it to
/// the outer terminal instead of swallowing it. Inside the wrapper every ESC
/// of the payload is doubled.
pub fn progress_passthrough((state, value): (u8, u8)) -> String {
    format!("\x1bPtmux;\x1b\x1b]9;4;{state};{value}\x07\x1b\\")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_icon_goes_before_the_name() {
        assert_eq!(inject(" #I:#W ", "X"), " #I:X#W ");
        assert_eq!(
            inject("#I:#{window_name}#{?window_flags,#{window_flags}, }", "X"),
            "#I:X#{window_name}#{?window_flags,#{window_flags}, }"
        );
        // A style right before the name stays in force for it.
        assert_eq!(inject(" #I:#[fg=red]#W ", "X"), " #I:#[fg=red]X#W ");
        // `##W` is an escaped hash followed by a literal W.
        assert_eq!(inject("##W #W", "X"), "##W X#W");
        // No name at all: the icon leads.
        assert_eq!(inject(" #I ", "X"), "X #I ");
        assert_eq!(inject("", "X"), "X");
    }

    #[test]
    fn icons_colour_inactive_tabs_and_keep_the_users_style() {
        let icon = icon_value(Some(Indicator::Permission), "!");
        assert_eq!(
            icon,
            format!(
                "#[push-default]#[fg={}]!#[default]#[pop-default] ",
                crate::theme::TMUX_ATTENTION
            )
        );
        assert_eq!(glyph_value(Some(Indicator::Done), "✓"), "✓ ");
        assert_eq!(icon_value(None, "x"), "");
        assert_eq!(glyph_value(None, "x"), "");
    }

    #[test]
    fn managing_and_unmanaging_are_symmetric() {
        let base = (" #I:#W ".to_string(), " #I:#W ".to_string());
        let on = manage("@3", &base);
        assert_eq!(
            on[0],
            set_window("@3", "window-status-format", " #I:#{@forestui_icon}#W ")
        );
        assert_eq!(
            on[1],
            set_window(
                "@3",
                "window-status-current-format",
                " #I:#{@forestui_glyph}#W "
            )
        );
        let off = unmanage("@3", false);
        for option in [
            "window-status-format",
            "window-status-current-format",
            "pane-border-status",
            "pane-border-format",
            ICON,
            GLYPH,
            MANAGED,
            UNSEEN,
        ] {
            assert!(
                off.contains(&unset_window("@3", option)),
                "{option} is not handed back"
            );
        }
        assert!(
            !unmanage("@3", true).contains(&unset_window("@3", UNSEEN)),
            "exit keeps the unseen flag for the next run"
        );
        assert_eq!(title_line("@3", false).len(), 2);
        assert_eq!(
            title_line("@3", true)[1],
            set_window("@3", "pane-border-format", TITLE_LINE_FORMAT)
        );
        assert_eq!(set_or_unset("@3", ICON, ""), unset_window("@3", ICON));
    }

    #[test]
    fn progress_maps_the_most_urgent_state() {
        assert_eq!(progress(None), (0, 0));
        assert_eq!(progress(Some(Indicator::Done)), (0, 0));
        assert_eq!(progress(Some(Indicator::Working)), (3, 0));
        assert_eq!(progress(Some(Indicator::Question)), (4, 100));
        assert_eq!(progress(Some(Indicator::Error)), (2, 100));
        assert_eq!(
            progress_passthrough((3, 0)),
            "\x1bPtmux;\x1b\x1b]9;4;3;0\x07\x1b\\"
        );
        assert_eq!(
            unseen_from_word(unseen_word(Indicator::Error)),
            Some(Indicator::Error)
        );
        assert_eq!(unseen_from_word("done\n"), Some(Indicator::Done));
        assert_eq!(unseen_from_word(""), None);
    }
}
