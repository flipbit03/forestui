//! The values a tab's look can take: where the agent icon goes, the separator
//! and its color, and what makes a custom one valid. `services::tmux_status`
//! draws with them.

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

#[cfg(test)]
mod tests {
    use super::*;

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
}
