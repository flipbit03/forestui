//! What forestui's windows look like in tmux, as tmux commands.
//!
//! Pure string building, kept apart from the app so every byte forestui hands
//! tmux can be tested. The app decides *what* each window shows
//! (`agent_status`, `app/agents.rs`); this module says *how*:
//!
//! - **Tab tags.** Every window forestui opens carries `@forestui_tag` — the
//!   launcher or kind it was opened with (`claude`, `yolo`, a custom button's
//!   tag, `edit`, `term`, `files`). The tag is drawn in the tab, dimmed, in
//!   front of the window name and a one-column separator, but it is never
//!   part of the name: the name stays the one string a Claude session shares
//!   with its window.
//! - **Tab icons.** A window running Claude shows its agent's state as a
//!   one-column glyph: in the separator's slot by default, so the tab never
//!   changes width, or before the tag or after the name.
//! - **Two references around the name.** A managed window gets a copy of the
//!   user's own `window-status-format` / `window-status-current-format` with
//!   `#{@forestui_before}` / `#{@forestui_after}` (inactive tab) or the
//!   `_active` pair (current tab) injected around the window name. forestui
//!   then only ever changes those four window options. On the active tab the
//!   separator and the icon are drawn plain, in the tab's own colour — user
//!   colours on the active tab's background are often unreadable.
//!
//! There is deliberately no pane title line: under tmux, Claude's pane title is
//! only its session name, which is the window's name again, so the line repeated
//! the tab and cost a row.
//! - **Outer tab.** A session option `@forestui_outer` carries the prefix the
//!   outer terminal's title shows, through `set-titles-string`.
//!
//! Every coloured piece wraps itself in `#[push-default]` / `#[pop-default]`:
//! it stores whatever style the user's format had at that point as the
//! default, styles its text, and resets to that default — so the window name
//! after it keeps the user's own colours. Verified on tmux 3.4.

use crate::agent_status::Indicator;

/// What a window is, stamped when forestui opens it. Window names are unique
/// among windows of the same kind only, and the editor button finds its
/// window by kind and path rather than by name.
pub const KIND: &str = "@forestui_kind";
/// What the tab shows before the name: the launcher or kind.
pub const TAG: &str = "@forestui_tag";
/// The path forestui opened the window in.
pub const PATH: &str = "@forestui_path";
/// The values the injected references expand to, inactive and active tab.
pub const BEFORE: &str = "@forestui_before";
pub const AFTER: &str = "@forestui_after";
pub const BEFORE_ACTIVE: &str = "@forestui_before_active";
pub const AFTER_ACTIVE: &str = "@forestui_after_active";
/// The previous release's icon references. Never written any more; stripped
/// from a format read back and unset when a window is managed, so a window
/// formatted by that release cannot keep a second icon.
pub const LEGACY_ICON: &str = "@forestui_icon";
pub const LEGACY_GLYPH: &str = "@forestui_glyph";
/// Marks a window as carrying forestui's formats, so the next run can find
/// what this one left: a tagged window keeps its look across a restart, and
/// a crashed run's untagged windows are cleaned.
pub const MANAGED: &str = "@forestui_managed";
/// A done/error the user has not looked at yet. Outlives forestui restarts on
/// purpose — it is the one piece of state a restart must not lose — and dies
/// with the window.
pub const UNSEEN: &str = "@forestui_unseen";
/// Session option: the outer terminal title's prefix.
pub const OUTER: &str = "@forestui_outer";

/// The window options a managed window carries a value for.
const WINDOW_FORMATS: [&str; 2] = ["window-status-format", "window-status-current-format"];

/// The kinds of window forestui opens.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WindowKind {
    Claude,
    Edit,
    Term,
    Files,
}

impl WindowKind {
    /// The value of [`KIND`].
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Claude => "claude",
            Self::Edit => "edit",
            Self::Term => "term",
            Self::Files => "files",
        }
    }
}

// ----------------------------------------------------------------- Tab look

/// Where a tagged tab draws its agent icon.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum IconPosition {
    /// Before the tag; the separator stays.
    Start,
    /// In the separator's slot, so the tab never changes width.
    #[default]
    Middle,
    /// After the name; the separator stays.
    End,
}

impl IconPosition {
    pub const ALL: [IconPosition; 3] = [Self::Start, Self::Middle, Self::End];

    /// The settings-file value.
    pub fn slug(self) -> &'static str {
        match self {
            Self::Start => "start",
            Self::Middle => "middle",
            Self::End => "end",
        }
    }

    pub fn from_slug(slug: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|p| p.slug() == slug)
    }

    /// One line on what the position does, for Settings.
    pub fn help(self) -> &'static str {
        match self {
            Self::Start => "The icon goes before the tag; the separator stays.",
            Self::Middle => "The icon takes the separator's place: the tab never changes width.",
            Self::End => "The icon goes after the name; the separator stays.",
        }
    }

    /// The next position, cycling — `forward` or back.
    pub fn step(self, forward: bool) -> Self {
        let index = Self::ALL.iter().position(|p| *p == self).unwrap_or(1);
        let len = Self::ALL.len();
        Self::ALL[if forward {
            (index + 1) % len
        } else {
            (index + len - 1) % len
        }]
    }
}

pub const DEFAULT_SEPARATOR: &str = "|";
pub const DEFAULT_SEPARATOR_COLOUR: &str = "colour75";

/// The separators Settings offers, `(label, character)`. Every one is a
/// single column wide, or the icon taking its slot would shift the tab. `:`
/// is deliberately absent: it is what names use, and the tag would read as
/// part of the name again.
pub const SEPARATORS: &[(&str, &str)] = &[
    ("space (blank)", " "),
    ("pipe", "|"),
    ("thin bar", "│"),
    ("heavy bar", "┃"),
    ("hyphen", "-"),
    ("middle dot", "·"),
    ("bullet", "•"),
    ("angle", "›"),
    ("double angle", "»"),
    ("slash", "/"),
];

/// The separator colours Settings offers, `(label, tmux colour)`. The empty
/// colour draws the separator in the tab's own colour. Yellow, red and green
/// are left out on purpose: they are the agent states' colours, and an idle
/// separator in green would read as "done".
pub const SEPARATOR_COLOURS: &[(&str, &str)] = &[
    ("tab text", ""),
    ("grey", "colour244"),
    ("light grey", "colour250"),
    ("white", "colour255"),
    ("blue", "colour75"),
    ("cyan", "colour73"),
    ("purple", "colour140"),
    ("pink", "colour175"),
];

/// Why `separator` cannot be a tab separator, or `None` when it can: exactly
/// one character, one column wide, not a control character, and not `#`,
/// which tmux would read as format syntax.
pub fn separator_error(separator: &str) -> Option<&'static str> {
    use unicode_width::UnicodeWidthChar;
    let mut chars = separator.chars();
    let (Some(c), None) = (chars.next(), chars.next()) else {
        return Some("must be one character");
    };
    if c == '#' {
        return Some("# is not allowed");
    }
    if c.is_control() || c.width() != Some(1) {
        return Some("must be 1 column wide");
    }
    None
}

/// Why `colour` cannot be a separator colour, or `None` when it can: empty
/// (the tab's own colour), `colour0`–`colour255`, or `#rrggbb`.
pub fn colour_error(colour: &str) -> Option<&'static str> {
    let valid = colour.is_empty()
        || colour.strip_prefix("colour").is_some_and(|n| {
            !n.is_empty()
                && n.len() <= 3
                && n.bytes().all(|b| b.is_ascii_digit())
                && n.parse::<u16>().is_ok_and(|n| n <= 255)
        })
        || colour
            .strip_prefix('#')
            .is_some_and(|hex| hex.len() == 6 && hex.bytes().all(|b| b.is_ascii_hexdigit()));
    (!valid).then_some("colour0–colour255 or #rrggbb")
}

/// How tabs look, from the settings. Built only through
/// [`TabLook::from_settings`] (or the dialog's validated values), so a
/// separator or colour here is always one tmux can take.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TabLook {
    pub dim: bool,
    pub position: IconPosition,
    pub separator: String,
    pub colour: String,
}

impl Default for TabLook {
    fn default() -> Self {
        Self {
            dim: true,
            position: IconPosition::Middle,
            separator: DEFAULT_SEPARATOR.into(),
            colour: DEFAULT_SEPARATOR_COLOUR.into(),
        }
    }
}

impl TabLook {
    /// The look the settings ask for; anything invalid falls back to its
    /// default rather than reaching tmux.
    pub fn from_settings(settings: &crate::models::Settings) -> Self {
        Self::new(
            settings.tab_tag_dim,
            &settings.tab_icon_position,
            &settings.tab_separator,
            &settings.tab_separator_colour,
        )
    }

    pub fn new(dim: bool, position: &str, separator: &str, colour: &str) -> Self {
        Self {
            dim,
            position: IconPosition::from_slug(position).unwrap_or_default(),
            separator: if separator_error(separator).is_none() {
                separator.to_string()
            } else {
                DEFAULT_SEPARATOR.into()
            },
            colour: if colour_error(colour).is_none() {
                colour.to_string()
            } else {
                DEFAULT_SEPARATOR_COLOUR.into()
            },
        }
    }
}

/// One piece of what a tab draws around its name. The tmux values and the
/// Settings preview are both built from these, so the preview cannot show a
/// layout tmux would not.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Piece<'a> {
    Tag(&'a str),
    Separator,
    Icon(Indicator, &'a str),
}

/// What goes before and after the window name. `tag` is `None` for a window
/// forestui did not open (a Claude typed by hand); `icon` is the indicator and
/// the glyph to draw it with.
pub fn pieces<'a>(
    position: IconPosition,
    tag: Option<&'a str>,
    icon: Option<(Indicator, &'a str)>,
) -> (Vec<Piece<'a>>, Vec<Piece<'a>>) {
    let icon = icon.map(|(indicator, glyph)| Piece::Icon(indicator, glyph));
    match (tag, icon) {
        (Some(tag), None) => (vec![Piece::Tag(tag), Piece::Separator], vec![]),
        (Some(tag), Some(icon)) => match position {
            IconPosition::Start => (vec![icon, Piece::Tag(tag), Piece::Separator], vec![]),
            IconPosition::Middle => (vec![Piece::Tag(tag), icon], vec![]),
            IconPosition::End => (vec![Piece::Tag(tag), Piece::Separator], vec![icon]),
        },
        (None, Some(icon)) => match position {
            IconPosition::End => (vec![], vec![icon]),
            IconPosition::Start | IconPosition::Middle => (vec![icon], vec![]),
        },
        (None, None) => (vec![], vec![]),
    }
}

/// `text` in `style`, handing the user's own style back afterwards.
fn styled(style: &str, text: &str) -> String {
    format!("#[push-default]#[{style}]{text}#[default]#[pop-default]")
}

/// The tmux colour each indicator is drawn in on an inactive tab.
fn colour(indicator: Indicator) -> &'static str {
    crate::theme::tmux_agent(indicator)
}

/// `pieces` as a tmux format value. The tag is dimmed on every tab (when the
/// look says so); the separator's colour and the icon's colour only on an
/// inactive one.
pub fn render(look: &TabLook, pieces: &[Piece<'_>], active: bool) -> String {
    let mut out = String::new();
    for piece in pieces {
        match piece {
            Piece::Tag(tag) if look.dim => out.push_str(&styled("dim", tag)),
            Piece::Tag(tag) => out.push_str(tag),
            Piece::Separator if !active && !look.colour.is_empty() => {
                out.push_str(&styled(&format!("fg={}", look.colour), &look.separator));
            }
            Piece::Separator => out.push_str(&look.separator),
            Piece::Icon(indicator, glyph) if !active => {
                out.push_str(&styled(&format!("fg={}", colour(*indicator)), glyph));
            }
            Piece::Icon(_, glyph) => out.push_str(glyph),
        }
    }
    out
}

/// The four option values for one window.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct TabValues {
    pub before: String,
    pub after: String,
    pub before_active: String,
    pub after_active: String,
}

impl TabValues {
    /// `(option, value)` for each of the four.
    pub fn options(&self) -> [(&'static str, &str); 4] {
        [
            (BEFORE, &self.before),
            (AFTER, &self.after),
            (BEFORE_ACTIVE, &self.before_active),
            (AFTER_ACTIVE, &self.after_active),
        ]
    }
}

/// What a window's four references expand to.
pub fn tab_values(look: &TabLook, tag: Option<&str>, icon: Option<(Indicator, &str)>) -> TabValues {
    let (before, after) = pieces(look.position, tag, icon);
    TabValues {
        before: render(look, &before, false),
        after: render(look, &after, false),
        before_active: render(look, &before, true),
        after_active: render(look, &after, true),
    }
}

// -------------------------------------------------------------- Injection

/// Insert `before` in front of the window name in a status format and
/// `after` right behind it.
///
/// Only a name at the format's top level counts — `#W`, `#{window_name}`, or
/// a modified one like `#{=20:window_name}`. Inside a conditional or a
/// comparison (`#{?window_zoomed_flag,#W+,#W}`,
/// `#{?#{==:#{window_name},zsh},…}`) the pieces would show only on one
/// branch, or change what is compared. `##` is an escaped `#`, never a name.
/// A format with no top-level name gets `before` at the front and `after` at
/// the end.
pub fn inject(format: &str, before: &str, after: &str) -> String {
    match name_span(format) {
        Some((start, end)) => format!(
            "{}{before}{}{after}{}",
            &format[..start],
            &format[start..end],
            &format[end..]
        ),
        None => format!("{before}{format}{after}"),
    }
}

/// Where the top-level window name sits in a format, as a byte range.
fn name_span(format: &str) -> Option<(usize, usize)> {
    let bytes = format.as_bytes();
    let mut depth = 0usize;
    let mut i = 0;
    while i < bytes.len() {
        match (bytes[i], bytes.get(i + 1)) {
            // `##`, `#}` and `#,` are tmux's escapes: a literal character,
            // never a name and never the end of a `#{…}`.
            (b'#', Some(b'#' | b'}' | b',')) => {
                i += 2;
                continue;
            }
            (b'#', Some(b'W')) if depth == 0 => return Some((i, i + 2)),
            (b'#', Some(b'{')) => {
                if depth == 0
                    && let Some(len) = window_name_len(&format[i..])
                {
                    return Some((i, i + len));
                }
                depth += 1;
                i += 2;
                continue;
            }
            (b'}', _) if depth > 0 => depth -= 1,
            _ => {}
        }
        i += 1;
    }
    None
}

/// The length of the `#{…}` at the front of `rest` when it is the window
/// name, possibly behind modifiers: `#{window_name}`, `#{=20:window_name}`,
/// `#{T:window_name}`.
fn window_name_len(rest: &str) -> Option<usize> {
    let inner = rest.strip_prefix("#{")?;
    let mut depth = 1usize;
    let mut end = None;
    for (index, c) in inner.char_indices() {
        match c {
            '{' => depth += 1,
            '}' => {
                depth -= 1;
                if depth == 0 {
                    end = Some(index);
                    break;
                }
            }
            _ => {}
        }
    }
    let end = end?;
    let body = &inner[..end];
    let named = body == "window_name" || (!body.contains('{') && body.ends_with(":window_name"));
    named.then_some(2 + end + 1)
}

/// Every reference forestui has ever injected, this release's and the
/// previous one's.
const INJECTED: [&str; 6] = [
    BEFORE,
    AFTER,
    BEFORE_ACTIVE,
    AFTER_ACTIVE,
    LEGACY_ICON,
    LEGACY_GLYPH,
];

/// `format` without forestui's references: the user's own format, from one
/// read back off a window forestui formatted — by this release or the one
/// before it.
pub fn strip_injected(format: &str) -> String {
    INJECTED.iter().fold(format.to_string(), |acc, option| {
        acc.replace(&format!("#{{{option}}}"), "")
    })
}

/// The outer terminal title: the prefix, then the forest's session name — a
/// grouped session's group is the base name the user knows, not the
/// pid-suffixed name of their terminal's session — and, when `hostname` is
/// set, the machine's short name. tmux expands `#{host_short}` itself, so it
/// names the machine running tmux, which over SSH is the remote one; forestui
/// only ever animates the prefix.
pub fn outer_title_format(hostname: bool) -> String {
    let base = "#{@forestui_outer}#{?session_grouped,#{session_group},#{session_name}}";
    if hostname {
        format!("{base} (#{{host_short}})")
    } else {
        base.to_string()
    }
}

/// The outer title's prefix: the glyph alone. A space after it would make
/// the title move two columns whenever an icon comes or goes, not one.
pub fn outer_prefix(glyph: Option<&str>) -> String {
    glyph.unwrap_or_default().to_string()
}

/// The argument lists that make `window` carry forestui's formats, built from
/// the user's own global formats. The previous release's icon options go,
/// so a window it formatted keeps nothing of that look.
pub fn manage(window: &str, base: &(String, String)) -> Vec<Vec<String>> {
    let reference = |option: &str| format!("#{{{option}}}");
    vec![
        set_window(
            window,
            WINDOW_FORMATS[0],
            &inject(&base.0, &reference(BEFORE), &reference(AFTER)),
        ),
        set_window(
            window,
            WINDOW_FORMATS[1],
            &inject(&base.1, &reference(BEFORE_ACTIVE), &reference(AFTER_ACTIVE)),
        ),
        set_window(window, MANAGED, "1"),
        unset_window(window, LEGACY_ICON),
        unset_window(window, LEGACY_GLYPH),
    ]
}

/// The argument lists that hand `window` back to the user's own settings.
/// `keep_unseen` is for forestui's own exit: the flag is what lets the next
/// run show a tick the user has not looked at yet.
pub fn unmanage(window: &str, keep_unseen: bool) -> Vec<Vec<String>> {
    let mut options: Vec<&str> = WINDOW_FORMATS
        .iter()
        .copied()
        .chain(INJECTED)
        .chain([MANAGED])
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

/// The value persisted for an unseen flag: the kind and the session it was
/// raised for, so a window that holds a different session by the time
/// forestui restarts does not hand the tick to the wrong one.
pub fn unseen_value(flag: Indicator, session: &str) -> String {
    let kind = match flag {
        Indicator::Error => "error",
        _ => "done",
    };
    format!("{kind}:{session}")
}

/// The flag and session back out of [`unseen_value`].
pub fn unseen_from_value(value: &str) -> Option<(Indicator, &str)> {
    let (kind, session) = value.trim().split_once(':')?;
    let flag = match kind {
        "done" => Indicator::Done,
        "error" => Indicator::Error,
        _ => return None,
    };
    (!session.is_empty()).then_some((flag, session))
}

/// The ConEmu progress state (OSC 9;4) for the outer terminal tab, from the
/// indicator the ring is on (`agent_status::ring_shown`): indeterminate for
/// working, the paused / warning look while something waits on the user,
/// error on an error, and cleared otherwise. `(state, progress)`.
///
/// Waiting (4) and error (2) are sent as themselves even though Windows
/// Terminal draws both as the same filled ring: other terminals and the
/// taskbar may not. Rotating the ring once a second was tried by hand in
/// Windows Terminal: no stutter, and re-sending a state does not restart the
/// spin.
pub fn progress(shown: Option<Indicator>) -> (u8, u8) {
    match shown {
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
    use crate::agent_status::SPINNERS;
    use unicode_width::UnicodeWidthStr;

    fn both(format: &str) -> String {
        inject(format, "B", "A")
    }

    #[test]
    fn the_references_go_around_the_name() {
        assert_eq!(both(" #I:#W "), " #I:B#WA ");
        assert_eq!(
            both("#I:#{window_name}#{?window_flags,#{window_flags}, }"),
            "#I:B#{window_name}A#{?window_flags,#{window_flags}, }"
        );
        // A style right before the name stays in force for it.
        assert_eq!(both(" #I:#[fg=red]#W "), " #I:#[fg=red]B#WA ");
        // `##W` is an escaped hash followed by a literal W.
        assert_eq!(both("##W #W"), "##W B#WA");
        // Only a top-level name: not inside a conditional or a comparison.
        assert_eq!(
            both("#{?window_zoomed_flag,#W+,#W} #I"),
            "B#{?window_zoomed_flag,#W+,#W} #IA"
        );
        assert_eq!(
            both("#{?#{==:#{window_name},zsh},Z,} #I:#W"),
            "#{?#{==:#{window_name},zsh},Z,} #I:B#WA"
        );
        // Escaped braces and commas do not end a conditional early.
        assert_eq!(both("#{?f,#},x}#W"), "#{?f,#},x}B#WA");
        // A modified name is still the name, and "after" is after its brace.
        assert_eq!(both(" #I:#{=20:window_name} "), " #I:B#{=20:window_name}A ");
        assert_eq!(both("#{T:window_name}#F"), "B#{T:window_name}A#F");
        // No name at all: before leads, after trails.
        assert_eq!(both(" #I "), "B #I A");
        assert_eq!(both(""), "BA");
    }

    /// A format read back off a window forestui formatted is the user's own
    /// again once stripped — this release's references and the previous
    /// release's icon alike — so formatting from it adds one set, not two.
    #[test]
    fn a_format_read_back_does_not_gain_a_second_set() {
        let user = " #I:#W ";
        let base = (user.to_string(), user.to_string());
        let on = manage("@3", &base);
        assert_eq!(
            on[0],
            set_window(
                "@3",
                "window-status-format",
                " #I:#{@forestui_before}#W#{@forestui_after} "
            )
        );
        assert_eq!(
            on[1],
            set_window(
                "@3",
                "window-status-current-format",
                " #I:#{@forestui_before_active}#W#{@forestui_after_active} "
            )
        );
        for args in &on[..2] {
            let injected = &args[5];
            assert_eq!(strip_injected(injected), user);
        }
        assert_eq!(strip_injected(" #I:#{@forestui_icon}#W "), user);
        assert_eq!(strip_injected(" #I:#{@forestui_glyph}#W "), user);
        assert!(
            on.contains(&unset_window("@3", LEGACY_ICON))
                && on.contains(&unset_window("@3", LEGACY_GLYPH)),
            "managing a window clears the previous release's icon options"
        );
    }

    #[test]
    fn managing_and_unmanaging_are_symmetric() {
        let off = unmanage("@3", false);
        for option in [
            "window-status-format",
            "window-status-current-format",
            BEFORE,
            AFTER,
            BEFORE_ACTIVE,
            AFTER_ACTIVE,
            LEGACY_ICON,
            LEGACY_GLYPH,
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
        assert_eq!(set_or_unset("@3", BEFORE, ""), unset_window("@3", BEFORE));
    }

    const DIM_YOLO: &str = "#[push-default]#[dim]yolo#[default]#[pop-default]";
    const BLUE_BAR: &str = "#[push-default]#[fg=colour75]|#[default]#[pop-default]";

    fn coloured(indicator: Indicator, glyph: &str) -> String {
        format!(
            "#[push-default]#[fg={}]{glyph}#[default]#[pop-default]",
            colour(indicator)
        )
    }

    /// Every row of the layout table, inactive and active, at the defaults.
    #[test]
    fn values_follow_the_layout_table() {
        let look = |position| TabLook {
            position,
            ..TabLook::default()
        };
        let working = Some((Indicator::Working, "◓"));
        let icon = coloured(Indicator::Working, "◓");
        let v = |values: TabValues| {
            (
                values.before,
                values.after,
                values.before_active,
                values.after_active,
            )
        };
        let s = String::from;

        // Tagged, no icon: the same in every position.
        for position in IconPosition::ALL {
            assert_eq!(
                v(tab_values(&look(position), Some("yolo"), None)),
                (
                    format!("{DIM_YOLO}{BLUE_BAR}"),
                    s(""),
                    format!("{DIM_YOLO}|"),
                    s("")
                )
            );
        }
        // Tagged, with an icon.
        assert_eq!(
            v(tab_values(
                &look(IconPosition::Start),
                Some("yolo"),
                working
            )),
            (
                format!("{icon}{DIM_YOLO}{BLUE_BAR}"),
                s(""),
                format!("◓{DIM_YOLO}|"),
                s("")
            )
        );
        assert_eq!(
            v(tab_values(
                &look(IconPosition::Middle),
                Some("yolo"),
                working
            )),
            (
                format!("{DIM_YOLO}{icon}"),
                s(""),
                format!("{DIM_YOLO}◓"),
                s("")
            )
        );
        assert_eq!(
            v(tab_values(&look(IconPosition::End), Some("yolo"), working)),
            (
                format!("{DIM_YOLO}{BLUE_BAR}"),
                icon.clone(),
                format!("{DIM_YOLO}|"),
                s("◓")
            )
        );
        // Untagged: the icon alone, in front unless the position is the end.
        for position in [IconPosition::Start, IconPosition::Middle] {
            assert_eq!(
                v(tab_values(&look(position), None, working)),
                (icon.clone(), s(""), s("◓"), s(""))
            );
        }
        assert_eq!(
            v(tab_values(&look(IconPosition::End), None, working)),
            (s(""), icon.clone(), s(""), s("◓"))
        );
        // Untagged with no icon draws nothing.
        assert_eq!(
            tab_values(&look(IconPosition::Middle), None, None),
            TabValues::default()
        );

        // The issue's own example.
        assert_eq!(
            tab_values(&TabLook::default(), Some("yolo"), working).before,
            "#[push-default]#[dim]yolo#[default]#[pop-default]\
             #[push-default]#[fg=colour220]◓#[default]#[pop-default]"
        );
    }

    #[test]
    fn dimming_and_colour_are_optional() {
        let plain = TabLook {
            dim: false,
            colour: String::new(),
            ..TabLook::default()
        };
        let values = tab_values(&plain, Some("edit"), None);
        assert_eq!(values.before, "edit|");
        assert_eq!(values.before_active, "edit|");
        let undimmed = TabLook {
            dim: false,
            ..TabLook::default()
        };
        assert_eq!(
            tab_values(&undimmed, Some("edit"), None).before,
            format!("edit{BLUE_BAR}")
        );
        let uncoloured = TabLook {
            colour: String::new(),
            ..TabLook::default()
        };
        let values = tab_values(&uncoloured, Some("yolo"), None);
        assert_eq!(values.before, format!("{DIM_YOLO}|"));
        assert_eq!(values.before_active, format!("{DIM_YOLO}|"));
    }

    /// The active tab draws its separator and icon in its own colour, in
    /// every position, whatever colour the look asks for.
    #[test]
    fn the_active_tab_has_no_colours_of_its_own() {
        for position in IconPosition::ALL {
            for (_, colour) in SEPARATOR_COLOURS {
                let look = TabLook {
                    position,
                    colour: colour.to_string(),
                    ..TabLook::default()
                };
                for indicator in [Indicator::Working, Indicator::Done, Indicator::Permission] {
                    let values = tab_values(&look, Some("yolo"), Some((indicator, "x")));
                    for value in [&values.before_active, &values.after_active] {
                        assert!(!value.contains("fg="), "{position:?} {colour}: {value}");
                    }
                }
            }
        }
    }

    /// Text tmux would draw for a value: every `#[…]` removed.
    fn visible(value: &str) -> String {
        let mut out = String::new();
        let mut rest = value;
        while let Some(start) = rest.find("#[") {
            out.push_str(&rest[..start]);
            match rest[start..].find(']') {
                Some(end) => rest = &rest[start + end + 1..],
                None => rest = "",
            }
        }
        out.push_str(rest);
        out
    }

    fn every_glyph() -> Vec<(Indicator, &'static str)> {
        let mut all: Vec<(Indicator, &'static str)> = SPINNERS
            .iter()
            .flat_map(|s| s.frames.iter().map(|f| (Indicator::Working, *f)))
            .collect();
        for indicator in [
            Indicator::Permission,
            Indicator::Question,
            Indicator::Done,
            Indicator::Error,
        ] {
            all.push((indicator, indicator.glyph(&SPINNERS[0], 0)));
        }
        all
    }

    /// The point of the middle position: an icon coming or going never
    /// changes how wide the tab is — for every separator offered and every
    /// glyph that can appear, inactive and active.
    #[test]
    fn the_middle_position_never_changes_the_tab_width() {
        for (_, separator) in SEPARATORS {
            let look = TabLook {
                separator: separator.to_string(),
                ..TabLook::default()
            };
            let idle = tab_values(&look, Some("yolo"), None);
            for glyph in every_glyph() {
                let busy = tab_values(&look, Some("yolo"), Some(glyph));
                for (a, b) in [
                    (
                        format!("{}{}", idle.before, idle.after),
                        format!("{}{}", busy.before, busy.after),
                    ),
                    (
                        format!("{}{}", idle.before_active, idle.after_active),
                        format!("{}{}", busy.before_active, busy.after_active),
                    ),
                ] {
                    assert_eq!(
                        visible(&a).width(),
                        visible(&b).width(),
                        "separator {separator:?}, glyph {glyph:?}"
                    );
                }
            }
        }
    }

    /// No value ends in a space unless the separator is one: the icon used
    /// to carry a trailing space that grew the tab by two columns.
    #[test]
    fn nothing_trails_a_space() {
        for position in IconPosition::ALL {
            for (_, separator) in SEPARATORS {
                let look = TabLook {
                    position,
                    separator: separator.to_string(),
                    ..TabLook::default()
                };
                for tag in [Some("yolo"), None] {
                    for icon in [None, Some((Indicator::Done, "✓"))] {
                        let values = tab_values(&look, tag, icon);
                        for (option, value) in values.options() {
                            let shown = visible(value);
                            if *separator != " " {
                                assert!(
                                    !shown.ends_with(' '),
                                    "{option} {position:?} {tag:?}: {value:?}"
                                );
                            }
                        }
                    }
                }
            }
        }
        assert_eq!(outer_prefix(Some("◐")), "◐");
        assert_eq!(outer_prefix(None), "");
    }

    #[test]
    fn every_preset_is_valid_and_the_rejects_say_why() {
        for (label, separator) in SEPARATORS {
            assert_eq!(separator_error(separator), None, "{label}");
            assert_ne!(*separator, ":", "a colon would read as part of the name");
        }
        for (label, colour) in SEPARATOR_COLOURS {
            assert_eq!(colour_error(colour), None, "{label}");
            for agent in [
                crate::theme::TMUX_WORKING,
                crate::theme::TMUX_ATTENTION,
                crate::theme::TMUX_DONE,
            ] {
                assert_ne!(*colour, agent, "{label} is an agent state's colour");
            }
        }
        assert_eq!(separator_error("ab"), Some("must be one character"));
        assert_eq!(separator_error(""), Some("must be one character"));
        assert_eq!(separator_error("#"), Some("# is not allowed"));
        assert_eq!(separator_error("😀"), Some("must be 1 column wide"));
        assert_eq!(separator_error("界"), Some("must be 1 column wide"));
        assert_eq!(separator_error("\t"), Some("must be 1 column wide"));
        assert_eq!(separator_error("\u{301}"), Some("must be 1 column wide"));
        assert_eq!(separator_error("+"), None);

        for good in ["", "colour0", "colour255", "#12abEF", "#FFFFFF"] {
            assert_eq!(colour_error(good), None, "{good}");
        }
        for bad in [
            "colour256",
            "colour",
            "colour-1",
            "colour1000",
            "#12345",
            "#1234567",
            "#ggggggg",
            "red",
            "colour 1",
        ] {
            assert_eq!(
                colour_error(bad),
                Some("colour0–colour255 or #rrggbb"),
                "{bad}"
            );
        }
    }

    #[test]
    fn a_look_from_bad_settings_falls_back_per_field() {
        let look = TabLook::new(false, "diagonal", "ab", "red");
        assert_eq!(
            look,
            TabLook {
                dim: false,
                ..TabLook::default()
            }
        );
        let look = TabLook::new(true, "end", "┃", "#00ff00");
        assert_eq!(look.position, IconPosition::End);
        assert_eq!(look.separator, "┃");
        assert_eq!(look.colour, "#00ff00");
        assert_eq!(IconPosition::Middle.step(true), IconPosition::End);
        assert_eq!(IconPosition::End.step(true), IconPosition::Start);
        assert_eq!(IconPosition::Start.step(false), IconPosition::End);
    }

    #[test]
    fn progress_maps_the_ring_state() {
        assert_eq!(progress(None), (0, 0));
        assert_eq!(progress(Some(Indicator::Permission)), (4, 100));
        assert_eq!(progress(Some(Indicator::Done)), (0, 0));
        assert_eq!(progress(Some(Indicator::Working)), (3, 0));
        assert_eq!(progress(Some(Indicator::Question)), (4, 100));
        assert_eq!(progress(Some(Indicator::Error)), (2, 100));
        assert_eq!(
            progress_passthrough((3, 0)),
            "\x1bPtmux;\x1b\x1b]9;4;3;0\x07\x1b\\"
        );
        assert_eq!(
            unseen_from_value(&unseen_value(Indicator::Error, "abc")),
            Some((Indicator::Error, "abc"))
        );
        assert_eq!(
            unseen_from_value("done:s-1\n"),
            Some((Indicator::Done, "s-1"))
        );
        assert_eq!(unseen_from_value("done"), None, "no session, no flag");
        assert_eq!(unseen_from_value(""), None);
    }

    #[test]
    fn the_outer_title_names_the_host_only_when_asked() {
        assert_eq!(
            outer_title_format(true),
            "#{@forestui_outer}#{?session_grouped,#{session_group},#{session_name}} (#{host_short})"
        );
        assert_eq!(
            outer_title_format(false),
            "#{@forestui_outer}#{?session_grouped,#{session_group},#{session_name}}"
        );
    }
}
