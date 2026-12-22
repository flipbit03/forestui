//! Drawing the Settings dialog and its pages.

use super::{CHROME, Column, Control, HOVERED, Hits, WIDE, checkbox, control, cycle, dialog};
use crate::app::ModalClick;
use crate::modal::{EDITORS, SettingsModal, SettingsTab};
use crate::services::tmux_status as ts;
use crate::theme;
use crate::ui::widgets;
use crate::ui::widgets::BUTTON_HEIGHT;
use ratatui::Frame;
use ratatui::layout::Rect;
use ratatui::style::Modifier;
use ratatui::text::{Line, Span};
use ratatui::widgets::Paragraph;

/// The tab bar, its rule, and the gap under it.
const SETTINGS_TAB_ROWS: u16 = 3;

/// One section of a Settings page: a header, muted help lines (wrapped to the
/// page width), and one control row or the branch-prefix input. The page is
/// laid out from this list, so its height is computed, never hand-counted.
struct SettingsSection {
    title: &'static str,
    /// Lines that say something about the setting's state — the
    /// integration's install status, how many custom buttons exist. Always
    /// shown.
    info: Vec<String>,
    /// Lines that explain the setting. The first thing a short terminal
    /// gives up, after the gaps.
    help: Vec<String>,
    body: SectionBody,
    /// The control the section holds, to keep it on screen when it has focus.
    focus: usize,
}

enum SectionBody {
    Controls(Vec<Control>),
    Prefix,
    /// A line drawn for show, with nothing to focus: the tab preview.
    Preview(Line<'static>),
}

impl SectionBody {
    fn rows(&self) -> u16 {
        match self {
            SectionBody::Controls(_) | SectionBody::Prefix => BUTTON_HEIGHT,
            SectionBody::Preview(_) => 1,
        }
    }
}

/// The focus a section with nothing to focus claims: none of the dialog's.
const NO_FOCUS: usize = usize::MAX;

/// How much of a page is drawn. A page that does not fit drops the gaps
/// between sections first, then the help lines; the state lines stay.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
struct Density {
    gaps: bool,
    help: bool,
}

const DENSITIES: [Density; 3] = [
    Density {
        gaps: true,
        help: true,
    },
    Density {
        gaps: false,
        help: true,
    },
    Density {
        gaps: false,
        help: false,
    },
];

impl SettingsSection {
    fn new(
        title: &'static str,
        info: &[&str],
        help: &[&str],
        width: u16,
        body: SectionBody,
        focus: usize,
    ) -> Self {
        let wrap = |lines: &[&str]| -> Vec<String> {
            lines
                .iter()
                .flat_map(|line| crate::ui::wrap_words(line, width as usize))
                .collect()
        };
        Self {
            title,
            info: wrap(info),
            help: wrap(help),
            body,
            focus,
        }
    }

    fn rows(&self, density: Density) -> u16 {
        let help = if density.help { self.help.len() } else { 0 };
        1 + (self.info.len() + help) as u16 + self.body.rows()
    }
}

/// Rows a page needs: its sections and, at full density, one blank row
/// between each two.
fn page_rows(sections: &[SettingsSection], density: Density) -> u16 {
    let body: u16 = sections.iter().map(|s| s.rows(density)).sum();
    let gaps = if density.gaps {
        (sections.len() as u16).saturating_sub(1)
    } else {
        0
    };
    body + gaps
}

/// The sections of one Settings page, at `width` columns.
fn settings_sections(modal: &SettingsModal, tab: SettingsTab, width: u16) -> Vec<SettingsSection> {
    let focused = |index: usize| modal.focus == index;
    let section = |title, help: &[&str], body, focus| {
        SettingsSection::new(title, &[], help, width, body, focus)
    };
    let stated = |title, info: &[&str], body, focus| {
        SettingsSection::new(title, info, &[], width, body, focus)
    };
    match tab {
        SettingsTab::General => {
            let editor = EDITORS
                .get(modal.editor_index)
                .map_or("", |(name, _)| *name);
            vec![
                section(
                    "DEFAULT EDITOR",
                    &[
                        "What a worktree's Editor button opens; (tmux) editors open in a tmux window.",
                    ],
                    SectionBody::Controls(vec![cycle(
                        editor,
                        focused(SettingsModal::FOCUS_EDITOR),
                        SettingsModal::FOCUS_EDITOR,
                    )]),
                    SettingsModal::FOCUS_EDITOR,
                ),
                section(
                    "BRANCH PREFIX",
                    &["Starts the branch name of every new worktree, as in feat/<name>."],
                    SectionBody::Prefix,
                    SettingsModal::FOCUS_PREFIX,
                ),
            ]
        }
        SettingsTab::Appearance => {
            let theme_name = crate::theme::by_slug(modal.theme_slug).map_or("", |t| t.name);
            // The style control animates at the chosen speed, so the dialog
            // itself previews what both pickers chose.
            let spinner = crate::agent_status::spinner(modal.agent_spinner);
            let frame_now =
                crate::agent_status::frame_at(crate::util::epoch_ms(), modal.agent_spinner_ms);
            let glyph = crate::agent_status::Indicator::Working.glyph(spinner, frame_now);
            let look = modal.tab_look();
            let position = modal.tab_icon_position;
            vec![
                section(
                    "THEME",
                    &["forestui's colours, previewed live while you pick."],
                    SectionBody::Controls(vec![control(
                        &format!("{theme_name}…"),
                        focused(SettingsModal::FOCUS_THEME),
                        theme::Variant::Normal,
                        SettingsModal::FOCUS_THEME,
                    )]),
                    SettingsModal::FOCUS_THEME,
                ),
                section(
                    "SPINNER STYLE",
                    &["What a working Claude session shows in tabs, the title and the sidebar."],
                    SectionBody::Controls(vec![control(
                        &format!("{glyph} {}…", spinner.name),
                        focused(SettingsModal::FOCUS_SPINNER),
                        theme::Variant::Normal,
                        SettingsModal::FOCUS_SPINNER,
                    )]),
                    SettingsModal::FOCUS_SPINNER,
                ),
                section(
                    "SPINNER SPEED",
                    &["How long each frame of the spinner stays up."],
                    SectionBody::Controls(vec![control(
                        &format!("{} ms…", modal.agent_spinner_ms),
                        focused(SettingsModal::FOCUS_SPEED),
                        theme::Variant::Normal,
                        SettingsModal::FOCUS_SPEED,
                    )]),
                    SettingsModal::FOCUS_SPEED,
                ),
                section(
                    "TAB PREVIEW",
                    &[
                        "tmux tabs as these settings draw them: idle, working, done, the current tab.",
                    ],
                    SectionBody::Preview(tab_preview(&look, glyph, width as usize)),
                    NO_FOCUS,
                ),
                section(
                    "TAB TAG",
                    &[
                        "What opened a window — claude, yolo, a custom button, edit, term, files — drawn before its name, never part of it.",
                    ],
                    SectionBody::Controls(vec![checkbox(
                        "Dim the tag",
                        modal.tab_tag_dim,
                        focused(SettingsModal::FOCUS_TAB_DIM),
                        SettingsModal::FOCUS_TAB_DIM,
                    )]),
                    SettingsModal::FOCUS_TAB_DIM,
                ),
                stated(
                    "TAB ICON POSITION",
                    &[position.help()],
                    SectionBody::Controls(vec![cycle(
                        position.slug(),
                        focused(SettingsModal::FOCUS_TAB_POSITION),
                        SettingsModal::FOCUS_TAB_POSITION,
                    )]),
                    SettingsModal::FOCUS_TAB_POSITION,
                ),
                section(
                    "TAB SEPARATOR",
                    &["Between the tag and the name. Always one column wide."],
                    SectionBody::Controls(vec![control(
                        &format!("{}…", separator_label(&modal.tab_separator)),
                        focused(SettingsModal::FOCUS_TAB_SEPARATOR),
                        theme::Variant::Normal,
                        SettingsModal::FOCUS_TAB_SEPARATOR,
                    )]),
                    SettingsModal::FOCUS_TAB_SEPARATOR,
                ),
                section(
                    "TAB SEPARATOR COLOUR",
                    &["On inactive tabs. The current tab draws it in its own colour."],
                    SectionBody::Controls(vec![control(
                        &format!("{}…", colour_label(&modal.tab_separator_colour)),
                        focused(SettingsModal::FOCUS_TAB_COLOUR),
                        theme::Variant::Normal,
                        SettingsModal::FOCUS_TAB_COLOUR,
                    )]),
                    SettingsModal::FOCUS_TAB_COLOUR,
                ),
            ]
        }
        SettingsTab::Claude => {
            let status = modal.integration_status.label();
            let summary = modal.buttons_summary();
            // forestui installs and updates it by itself — unless the user
            // uninstalled it, which is remembered (issue #76).
            let auto =
                crate::services::claude_plugin::auto_install_summary(modal.claude_plugin_opted_out);
            vec![
                stated(
                    "CLAUDE CODE INTEGRATION",
                    &[status.as_str(), auto],
                    SectionBody::Controls(vec![control(
                        "Manage Integration...",
                        focused(SettingsModal::FOCUS_INTEGRATION),
                        theme::Variant::Normal,
                        SettingsModal::FOCUS_INTEGRATION,
                    )]),
                    SettingsModal::FOCUS_INTEGRATION,
                ),
                section(
                    "REMOTE CONTROL",
                    &["Sessions forestui starts can be picked up from the Claude app."],
                    SectionBody::Controls(vec![checkbox(
                        "Start sessions with Remote Control",
                        modal.remote_control,
                        focused(SettingsModal::FOCUS_REMOTE_CONTROL),
                        SettingsModal::FOCUS_REMOTE_CONTROL,
                    )]),
                    SettingsModal::FOCUS_REMOTE_CONTROL,
                ),
                stated(
                    "CUSTOM CLAUDE BUTTONS",
                    &[summary.as_str()],
                    SectionBody::Controls(vec![control(
                        "Manage Custom Buttons...",
                        focused(SettingsModal::FOCUS_MANAGE),
                        theme::Variant::Normal,
                        SettingsModal::FOCUS_MANAGE,
                    )]),
                    SettingsModal::FOCUS_MANAGE,
                ),
            ]
        }
        SettingsTab::Terminal => {
            let example = match &modal.hostname {
                Some(host) => {
                    format!("Adds the machine's name to the title: forestui-forest ({host})")
                }
                None => "Adds the machine's name to the terminal title.".to_string(),
            };
            let ring = match modal.agent_terminal_progress {
                None => "Auto",
                Some(true) => "On",
                Some(false) => "Off",
            };
            vec![
                section(
                    "TERMINAL TITLE",
                    &[example.as_str()],
                    SectionBody::Controls(vec![checkbox(
                        "Show hostname in title",
                        modal.title_hostname,
                        focused(SettingsModal::FOCUS_HOSTNAME),
                        SettingsModal::FOCUS_HOSTNAME,
                    )]),
                    SettingsModal::FOCUS_HOSTNAME,
                ),
                section(
                    "ACTIVITY RING (OSC 9;4)",
                    &[
                        "Agent activity as a ring on your terminal's tab icon.",
                        "Auto turns it on for Windows Terminal, Ghostty and ConEmu.",
                    ],
                    SectionBody::Controls(vec![cycle(
                        ring,
                        focused(SettingsModal::FOCUS_PROGRESS),
                        SettingsModal::FOCUS_PROGRESS,
                    )]),
                    SettingsModal::FOCUS_PROGRESS,
                ),
            ]
        }
    }
}

pub(super) fn draw(frame: &mut Frame, modal: &SettingsModal, area: Rect, hits: &mut Hits) {
    // Every page gets the tallest page's rows, so the box does not change
    // size as the tabs turn. Help lines wrap, so that depends on the width
    // the box will have: the content is the box less its borders and padding.
    let width = widgets::centered_rect(WIDE, 1, area)
        .width
        .saturating_sub(6);
    let tallest = SettingsTab::ALL
        .iter()
        .map(|tab| page_rows(&settings_sections(modal, *tab, width), DENSITIES[0]))
        .max()
        .unwrap_or(0);
    let height = CHROME + SETTINGS_TAB_ROWS + tallest + 1 + BUTTON_HEIGHT;
    let rect = widgets::centered_rect(WIDE, height, area);
    let mut column = dialog(frame, rect, "Settings", theme::title());

    settings_tabs(frame, modal, &mut column, hits);

    // On a terminal too short for the whole dialog the page gives up rows,
    // never Save and Cancel.
    let rows = tallest.min(column.remaining().saturating_sub(BUTTON_HEIGHT + 1));
    // Told to the dialog, so a page with no room for any section takes its
    // controls out of the focus ring until the terminal grows.
    modal.page_rows.set(rows);
    if rows > 0 && rows < SettingsModal::MIN_PAGE_ROWS {
        column.text(
            frame,
            "Make the terminal taller to see this page.",
            theme::muted(),
        );
        for _ in 1..rows {
            column.gap();
        }
    } else if let Some(page_rect) = column.take(rows) {
        let sections = settings_sections(modal, modal.tab, width);
        let hidden = settings_page(frame, modal, sections, page_rect, hits);
        // Say so on the tab bar's rule, which is always there, when Tab
        // reaches sections the page has no room to show.
        // Only right of the tab labels: on a narrow box the long form would
        // cover the selected tab's underline, so it shortens, then gives up.
        let tabs: u16 = SettingsTab::ALL
            .iter()
            .map(|tab| tab.label().chars().count() as u16 + 3)
            .sum();
        let room = page_rect.width.saturating_sub(tabs + 1);
        let forms: &[&str] = match hidden {
            (true, true) => &[" ↑↓ more — Tab ", " ↑↓ "],
            (true, false) => &[" ↑ more — Shift+Tab ", " ↑ "],
            (false, true) => &[" ↓ more — Tab ", " ↓ "],
            (false, false) => &[],
        };
        let hint = forms
            .iter()
            .copied()
            .find(|form| form.chars().count() as u16 <= room);
        if let Some(hint) = hint {
            let width = hint.chars().count() as u16;
            let rule = Rect {
                x: (page_rect.x + page_rect.width).saturating_sub(width + 1),
                y: page_rect.y.saturating_sub(SETTINGS_TAB_ROWS - 1),
                width: width.min(page_rect.width),
                height: 1,
            };
            frame.render_widget(
                Paragraph::new(Line::from(Span::styled(hint, theme::muted()))),
                rule,
            );
        }
    }
    column.gap();
    column.controls(
        frame,
        hits,
        vec![
            control(
                "Save",
                modal.focus == SettingsModal::FOCUS_SAVE,
                theme::Variant::Primary,
                SettingsModal::FOCUS_SAVE,
            ),
            control(
                "Cancel",
                modal.focus == SettingsModal::FOCUS_CANCEL,
                theme::Variant::Normal,
                SettingsModal::FOCUS_CANCEL,
            ),
        ],
        true,
    );
}

/// Draw a page into `area`. When it does not fit, the gaps between sections
/// go first, then the help lines; when even that does not fit, the page
/// shows a window of whole sections. The window is the dialog's
/// `settings_scroll`, and it moves only to bring the focused section into
/// view — never because of a click on something already visible, which
/// would slide the next click onto a different control. A control is never
/// drawn over another. Returns whether sections are hidden above and below.
fn settings_page(
    frame: &mut Frame,
    modal: &SettingsModal,
    sections: Vec<SettingsSection>,
    area: Rect,
    hits: &mut Hits,
) -> (bool, bool) {
    let density = DENSITIES
        .into_iter()
        .find(|d| page_rows(&sections, *d) <= area.height)
        .unwrap_or(DENSITIES[2]);
    let fits = page_rows(&sections, density) <= area.height;
    let mut first = if fits {
        0
    } else {
        modal.scroll.get().min(sections.len().saturating_sub(1))
    };
    let focused = sections.iter().position(|s| s.focus == modal.focus);
    let fit_focused = |first: &mut usize, height: u16| {
        if let Some(focused) = focused {
            *first = (*first).min(focused);
            while *first < focused && page_rows(&sections[*first..=focused], density) > height {
                *first += 1;
            }
        }
    };
    let mut sticky = None;
    if !fits {
        fit_focused(&mut first, area.height);
        // A preview the window scrolled past stays pinned above it, header
        // and line only: the controls below are what it previews. Whenever
        // it is scrolled past, whatever has the focus — tying it to the focus
        // would add and remove its rows as focus moves, sliding the page
        // under a pointer about to click.
        let preview = sections
            .iter()
            .position(|s| matches!(s.body, SectionBody::Preview(_)));
        if let Some(preview) = preview
            && preview < first
            && let SectionBody::Preview(line) = &sections[preview].body
        {
            let rows = 1 + sections[preview].body.rows();
            if area.height >= rows + 1 + BUTTON_HEIGHT {
                fit_focused(&mut first, area.height - rows);
                sticky = Some((sections[preview].title, line.clone()));
            }
        }
    }
    modal.scroll.set(first);

    let total = sections.len();
    let mut last = first;
    let mut page = Column::new(area);
    if let Some((title, line)) = sticky {
        page.line(frame, widgets::section(title));
        page.line(frame, line);
    }
    for (index, section) in sections.into_iter().enumerate().skip(first) {
        let gap = u16::from(index > first && density.gaps);
        // The focused section on its own is taller than the page: keep its
        // header and control, and lose its text, rather than draw nothing.
        let bare = index == first && page.remaining() < section.rows(density);
        let rows = if bare {
            1 + section.body.rows()
        } else {
            gap + section.rows(density)
        };
        if page.remaining() < rows {
            break;
        }
        if gap > 0 {
            page.gap();
        }
        page.line(frame, widgets::section(section.title));
        if !bare {
            for line in section.info {
                page.text(frame, line, theme::muted());
            }
        }
        if density.help && !bare {
            for line in section.help {
                page.text(frame, line, theme::muted());
            }
        }
        match section.body {
            SectionBody::Controls(controls) => page.controls(frame, hits, controls, false),
            SectionBody::Prefix => page.input(
                frame,
                hits,
                &modal.branch_prefix,
                modal.focus,
                SettingsModal::FOCUS_PREFIX,
            ),
            SectionBody::Preview(line) => page.line(frame, line),
        }
        last = index;
    }
    (first > 0, last + 1 < total)
}

/// A separator as Settings names it: the preset's label and the character,
/// or the custom character alone.
fn separator_label(separator: &str) -> String {
    match crate::tab_look::SEPARATORS
        .iter()
        .find(|(_, value)| *value == separator)
    {
        Some((label, " ")) => label.to_string(),
        Some((label, value)) => format!("{label} {value}"),
        None => format!("custom {separator}"),
    }
}

/// A separator colour as Settings names it.
fn colour_label(colour: &str) -> String {
    match crate::tab_look::SEPARATOR_COLOURS
        .iter()
        .find(|(_, value)| *value == colour)
    {
        Some((label, "")) => label.to_string(),
        Some((label, value)) => format!("{label} ({value})"),
        None => format!("custom ({colour})"),
    }
}

/// The sample tabs the Appearance page shows: one idle, one working (with
/// `glyph`, the spinner's current frame), one done, all inactive, and the
/// working one again as the current tab. Built from the same pieces the tmux
/// values are, in the colours tmux would draw them.
/// Samples that would not fit `width` columns are left out, rather than one
/// cut off mid-name.
fn tab_preview(look: &ts::TabLook, glyph: &'static str, width: usize) -> Line<'static> {
    use crate::agent_status::Indicator;
    use unicode_width::UnicodeWidthStr;
    let base = theme::secondary();
    let samples = [
        (None, false),
        (Some((Indicator::Working, glyph)), false),
        (Some((Indicator::Done, "✓")), false),
        (Some((Indicator::Working, glyph)), true),
    ];
    let mut spans: Vec<Span<'static>> = Vec::new();
    let mut used = 0;
    for (index, (icon, active)) in samples.into_iter().enumerate() {
        let mut sample: Vec<Span<'static>> = Vec::new();
        if index > 0 {
            sample.push(Span::raw("   "));
        }
        let text = if active {
            base.add_modifier(Modifier::BOLD)
        } else {
            base
        };
        let (before, after) = ts::pieces(look.position, Some("yolo"), icon);
        let piece = |piece: &ts::Piece<'_>| -> Span<'static> {
            match *piece {
                ts::Piece::Tag(tag) => Span::styled(
                    tag.to_string(),
                    if look.dim {
                        text.add_modifier(Modifier::DIM)
                    } else {
                        text
                    },
                ),
                ts::Piece::Separator => {
                    let colour = (!active)
                        .then(|| theme::tmux_colour(&look.colour))
                        .flatten();
                    Span::styled(look.separator.clone(), colour.map_or(text, |c| text.fg(c)))
                }
                ts::Piece::Icon(indicator, glyph) => {
                    let colour = (!active)
                        .then(|| theme::tmux_colour(theme::tmux_agent(indicator)))
                        .flatten();
                    Span::styled(glyph.to_string(), colour.map_or(text, |c| text.fg(c)))
                }
            }
        };
        sample.push(Span::styled("7:", text));
        sample.extend(before.iter().map(piece));
        sample.push(Span::styled("myrepo:feature", text));
        sample.extend(after.iter().map(piece));
        if active {
            sample.push(Span::styled("*", text));
        }
        let wide: usize = sample.iter().map(|s| s.content.width()).sum();
        if used + wide > width {
            break;
        }
        used += wide;
        spans.extend(sample);
    }
    Line::from(spans)
}

/// The tab bar: one label per page, the current one filled (accent while the
/// bar has focus) and underlined by a heavy stretch of the rule below.
/// Each tab is a click target that selects its page.
fn settings_tabs(frame: &mut Frame, modal: &SettingsModal, column: &mut Column, hits: &mut Hits) {
    let Some(bar) = column.take(1) else {
        return;
    };
    let focused = modal.focus == SettingsModal::FOCUS_TABS;
    let hovered = HOVERED.with(|cell| cell.get());
    let mut spans: Vec<Span<'static>> = Vec::new();
    let mut rule: Vec<Span<'static>> = Vec::new();
    let mut x = bar.x;
    let right = bar.x + bar.width;
    for (index, tab) in SettingsTab::ALL.iter().enumerate() {
        let label = format!(" {} ", tab.label());
        let width = label.chars().count() as u16;
        let selected = *tab == modal.tab;
        let under_pointer = hovered == Some((SettingsModal::FOCUS_TABS, ModalClick::Row(index)));
        let style = match (selected, focused) {
            (true, true) => theme::cursor().add_modifier(Modifier::BOLD),
            (true, false) => theme::cursor_unfocused().add_modifier(Modifier::BOLD),
            (false, _) if under_pointer => theme::action(false, theme::Variant::Normal, true),
            (false, _) => theme::secondary(),
        };
        let visible = width.min(right.saturating_sub(x));
        if visible > 0 {
            hits.push((
                Rect {
                    x,
                    y: bar.y,
                    width: visible,
                    height: 1,
                },
                SettingsModal::FOCUS_TABS,
                ModalClick::Row(index),
            ));
        }
        spans.push(Span::styled(label, style));
        let (glyph, rule_style) = if selected {
            ("━", theme::border_focused())
        } else {
            ("─", theme::border())
        };
        rule.push(Span::styled(glyph.repeat(width as usize), rule_style));
        if index + 1 < SettingsTab::ALL.len() {
            spans.push(Span::raw(" "));
            rule.push(Span::styled("─", theme::border()));
        }
        x = x.saturating_add(width + 1);
    }
    let used = x.saturating_sub(bar.x + 1);
    rule.push(Span::styled(
        "─".repeat(bar.width.saturating_sub(used) as usize),
        theme::border(),
    ));
    frame.render_widget(Paragraph::new(Line::from(spans)), bar);
    column.line(frame, Line::from(rule));
    column.gap();
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::modal::Modal;
    use crate::models::Settings;
    use crate::ui::modals::test_support::{cell_of, index_at, render, render_with_hits};

    /// Each page draws its own sections and nothing of the others', the old
    /// shared row is gone, and the box is the same size on every page — and
    /// fits a 40-row terminal with Save and Cancel on screen.
    #[test]
    fn settings_pages_draw_their_own_sections_at_one_size() {
        let expected: [(SettingsTab, &[&str]); 4] = [
            (SettingsTab::General, &["DEFAULT EDITOR", "BRANCH PREFIX"]),
            (
                SettingsTab::Appearance,
                &["THEME", "SPINNER STYLE", "SPINNER SPEED"],
            ),
            (
                SettingsTab::Claude,
                &[
                    "CLAUDE CODE INTEGRATION",
                    "REMOTE CONTROL",
                    "CUSTOM CLAUDE BUTTONS",
                ],
            ),
            (
                SettingsTab::Terminal,
                &["TERMINAL TITLE", "ACTIVITY RING (OSC 9;4)"],
            ),
        ];
        let all_headers: Vec<&str> = expected
            .iter()
            .flat_map(|(_, h)| h.iter().copied())
            .collect();
        let mut boxes = Vec::new();
        for (tab, headers) in expected {
            let mut modal = SettingsModal::new(&Settings::default());
            modal.tab = tab;
            let screen = render(&Modal::Settings(Box::new(modal)), 160, 40);
            assert!(!screen.contains("THEME · AGENT STATUS"), "{screen}");
            assert!(!screen.contains("Tab progress"), "{screen}");
            for header in &all_headers {
                let here = headers.contains(header);
                // "THEME" is also a prefix of nothing else, but "REMOTE
                // CONTROL" and friends must only be on their own page.
                let shown = screen
                    .lines()
                    .any(|line| line.trim_start_matches(['│', ' ']).starts_with(header));
                assert_eq!(shown, here, "{tab:?}: {header} shown={shown}:\n{screen}");
            }
            assert!(screen.contains("│  Save  │"), "{tab:?}:\n{screen}");
            let top = screen
                .lines()
                .position(|l| l.contains('┌'))
                .unwrap_or_default();
            let bottom = screen
                .lines()
                .collect::<Vec<_>>()
                .iter()
                .rposition(|l| l.contains('└'))
                .unwrap_or_default();
            boxes.push((top, bottom));
        }
        assert!(boxes.windows(2).all(|w| w[0] == w[1]), "{boxes:?}");
    }

    /// On a terminal too short for the whole dialog, no control is drawn
    /// over another and whatever has the focus is on screen: the help lines
    /// go first, then the page scrolls by whole sections. Save and Cancel stay.
    #[test]
    fn settings_pages_degrade_without_overlap_on_short_terminals() {
        for (width, height) in [
            (60, 20),
            (80, 18),
            (80, 22),
            (80, 24),
            (80, 30),
            (120, 31),
            (160, 40),
        ] {
            for tab in SettingsTab::ALL {
                let mut probe = SettingsModal::new(&Settings::default());
                probe.select_tab(tab);
                for focus in probe.ring() {
                    let mut modal = SettingsModal::new(&Settings::default());
                    modal.select_tab(tab);
                    modal.focus = focus;
                    let wrapped = Modal::Settings(Box::new(modal));
                    let (screen, hits) = render_with_hits(&wrapped, width, height);
                    let at = format!("{width}x{height} {tab:?} focus {focus}");
                    for (i, (a, ai, _)) in hits.iter().enumerate() {
                        for (b, bi, _) in hits.iter().skip(i + 1) {
                            assert!(
                                !a.intersects(*b) || ai == bi,
                                "{at}: controls {ai} and {bi} overlap:\n{screen}"
                            );
                        }
                    }
                    assert!(
                        hits.iter().any(|(_, i, _)| *i == focus),
                        "{at}: the focused control is not on screen:\n{screen}"
                    );
                    // The selected tab's underline is never covered by
                    // the "more" hint.
                    assert_eq!(
                        screen.chars().filter(|c| *c == '━').count(),
                        tab.label().chars().count() + 2,
                        "{at}: the tab underline is broken:\n{screen}"
                    );
                    for index in [SettingsModal::FOCUS_SAVE, SettingsModal::FOCUS_CANCEL] {
                        assert!(hits.iter().any(|(_, i, _)| *i == index), "{at}:\n{screen}");
                    }
                }
            }
        }
    }

    /// A short terminal drops gaps before help, and never the state lines:
    /// the integration's install status and the custom-button count stay.
    #[test]
    fn settings_compaction_keeps_the_state_lines() {
        for height in [22, 24, 30] {
            let mut modal = SettingsModal::new(&Settings::default());
            modal.select_tab(SettingsTab::Claude);
            modal.focus = SettingsModal::FOCUS_MANAGE;
            let status = modal.integration_status.label();
            let screen = render(&Modal::Settings(Box::new(modal)), 80, height);
            assert!(
                screen.contains("No custom buttons configured"),
                "{height}:\n{screen}"
            );
            let mut modal = SettingsModal::new(&Settings::default());
            modal.select_tab(SettingsTab::Claude);
            modal.focus = SettingsModal::FOCUS_INTEGRATION;
            let screen = render(&Modal::Settings(Box::new(modal)), 80, height);
            assert!(screen.contains(&status), "{height}:\n{screen}");
        }
        // 80x30 has room for every Claude section once the gaps go.
        let mut modal = SettingsModal::new(&Settings::default());
        modal.select_tab(SettingsTab::Claude);
        let (screen, hits) = render_with_hits(&Modal::Settings(Box::new(modal)), 80, 30);
        for index in SettingsTab::Claude.controls() {
            assert!(
                hits.iter().any(|(_, i, _)| i == index),
                "{index}:\n{screen}"
            );
        }
    }

    /// Focusing a control that is already on screen — what a click does —
    /// does not scroll the page, so a second click lands on the same control.
    /// When sections are hidden, the page says so.
    #[test]
    fn settings_scroll_holds_still_for_a_visible_control() {
        let mut modal = SettingsModal::new(&Settings::default());
        modal.select_tab(SettingsTab::Claude);
        modal.focus = SettingsModal::FOCUS_MANAGE;
        let mut wrapped = Modal::Settings(Box::new(modal));
        let (screen, hits) = render_with_hits(&wrapped, 80, 24);
        assert!(screen.contains("↑ more"), "{screen}");
        let place = |hits: &Hits, index: usize| {
            hits.iter()
                .find(|(_, i, _)| *i == index)
                .map(|(rect, _, _)| *rect)
        };
        let manage = place(&hits, SettingsModal::FOCUS_MANAGE);
        let visible: Vec<usize> = SettingsTab::Claude
            .controls()
            .iter()
            .copied()
            .filter(|i| place(&hits, *i).is_some())
            .collect();
        assert!(manage.is_some(), "{screen}");
        for index in visible {
            let before = place(&hits, index);
            assert!(wrapped.set_focus(index));
            let (screen, hits) = render_with_hits(&wrapped, 80, 24);
            assert_eq!(place(&hits, index), before, "{index} moved:\n{screen}");
        }
        // Focus on Save leaves the window where it was, too.
        assert!(wrapped.set_focus(SettingsModal::FOCUS_SAVE));
        let (_, hits) = render_with_hits(&wrapped, 80, 24);
        assert_eq!(place(&hits, SettingsModal::FOCUS_MANAGE), manage);
    }

    /// A terminal too short for any section says so, and the dialog learns
    /// the page is out of reach — so Tab skips it — while Save and Cancel stay.
    #[test]
    fn settings_a_page_with_no_room_says_so() {
        let modal = Modal::Settings(Box::new(SettingsModal::new(&Settings::default())));
        let (screen, hits) = render_with_hits(&modal, 80, 16);
        let Modal::Settings(m) = &modal else {
            unreachable!()
        };
        assert!(!m.page_reachable(), "{screen}");
        assert!(screen.contains("Make the terminal taller"), "{screen}");
        assert!(
            m.ring().iter().all(|i| hits.iter().any(|(_, h, _)| h == i)),
            "{screen}"
        );
        // Tall enough again, and the page is back.
        let (screen, _) = render_with_hits(&modal, 80, 30);
        assert!(m.page_reachable(), "{screen}");
    }

    /// The preview draws the dialog's unsaved look: each position puts the
    /// icon where tmux will, and the middle one keeps every tab's width.
    #[test]
    fn the_tab_preview_follows_the_position() {
        let text = |position| {
            let look = ts::TabLook {
                position,
                ..ts::TabLook::default()
            };
            tab_preview(&look, "◓", usize::MAX)
                .spans
                .iter()
                .map(|s| s.content.to_string())
                .collect::<String>()
        };
        assert_eq!(
            text(crate::tab_look::IconPosition::Middle),
            "7:yolo|myrepo:feature   7:yolo◓myrepo:feature   7:yolo✓myrepo:feature   7:yolo◓myrepo:feature*"
        );
        assert_eq!(
            text(crate::tab_look::IconPosition::Start),
            "7:yolo|myrepo:feature   7:◓yolo|myrepo:feature   7:✓yolo|myrepo:feature   7:◓yolo|myrepo:feature*"
        );
        assert_eq!(
            text(crate::tab_look::IconPosition::End),
            "7:yolo|myrepo:feature   7:yolo|myrepo:feature◓   7:yolo|myrepo:feature✓   7:yolo|myrepo:feature◓*"
        );

        // In the real colours: a dim tag, a blue separator, a yellow spinner
        // — and on the current tab, the separator and icon in its own.
        let line = tab_preview(&ts::TabLook::default(), "◓", usize::MAX);
        let span = |text: &str, nth: usize| {
            line.spans
                .iter()
                .filter(|s| s.content == text)
                .nth(nth)
                .unwrap_or_else(|| panic!("{text} #{nth}"))
                .style
        };
        assert!(span("yolo", 0).add_modifier.contains(Modifier::DIM));
        assert_eq!(span("|", 0).fg, theme::tmux_colour("colour75"));
        assert_eq!(span("◓", 0).fg, theme::tmux_colour(theme::TMUX_WORKING));
        assert_eq!(span("✓", 0).fg, theme::tmux_colour(theme::TMUX_DONE));
        assert_eq!(
            span("◓", 1).fg,
            theme::secondary().fg,
            "the current tab's icon is plain"
        );
        let undimmed = ts::TabLook {
            dim: false,
            colour: String::new(),
            ..ts::TabLook::default()
        };
        let line = tab_preview(&undimmed, "◓", usize::MAX);
        let tag = line
            .spans
            .iter()
            .find(|s| s.content == "yolo")
            .map(|s| s.style);
        assert!(tag.is_some_and(|s| !s.add_modifier.contains(Modifier::DIM)));
        let bar = line
            .spans
            .iter()
            .find(|s| s.content == "|")
            .map(|s| s.style);
        assert_eq!(bar.and_then(|s| s.fg), theme::secondary().fg);
    }

    /// Moving the focus between controls already on screen — what a click
    /// does — never slides the page, pinned preview or not.
    #[test]
    fn the_pinned_preview_does_not_slide_the_page() {
        for (width, height) in [(120, 30), (80, 24)] {
            let mut modal = SettingsModal::new(&Settings::default());
            modal.select_tab(SettingsTab::Appearance);
            modal.focus = SettingsModal::FOCUS_TAB_COLOUR;
            let mut wrapped = Modal::Settings(Box::new(modal));
            let (_, hits) = render_with_hits(&wrapped, width, height);
            let place = |hits: &Hits, index: usize| {
                hits.iter()
                    .find(|(_, i, _)| *i == index)
                    .map(|(rect, _, _)| *rect)
            };
            let visible: Vec<(usize, Option<Rect>)> = SettingsTab::Appearance
                .controls()
                .iter()
                .chain(&[SettingsModal::FOCUS_SAVE])
                .map(|i| (*i, place(&hits, *i)))
                .filter(|(_, rect)| rect.is_some())
                .collect();
            for (index, before) in &visible {
                assert!(wrapped.set_focus(*index));
                let (screen, hits) = render_with_hits(&wrapped, width, height);
                for (other, rect) in &visible {
                    assert_eq!(
                        place(&hits, *other),
                        *rect,
                        "{width}x{height}: focusing {index} moved {other}:\n{screen}"
                    );
                }
                assert_eq!(place(&hits, *index), *before);
            }
        }
    }

    /// A preview too wide for the page loses whole samples, never half of
    /// one; on an 80-column terminal the three inactive ones still show.
    #[test]
    fn the_tab_preview_drops_samples_that_do_not_fit() {
        let text = |width| {
            tab_preview(&ts::TabLook::default(), "◓", width)
                .spans
                .iter()
                .map(|s| s.content.to_string())
                .collect::<String>()
        };
        assert_eq!(
            text(74),
            "7:yolo|myrepo:feature   7:yolo◓myrepo:feature   7:yolo✓myrepo:feature"
        );
        assert_eq!(text(30), "7:yolo|myrepo:feature");
        let mut modal = SettingsModal::new(&Settings::default());
        modal.select_tab(SettingsTab::Appearance);
        let screen = render(&Modal::Settings(Box::new(modal)), 80, 80);
        assert!(screen.contains("7:yolo✓myrepo:feature"), "{screen}");
        assert!(!screen.contains("7:yolo✓myrepo:fea "), "{screen}");
    }

    /// On a terminal too short for the page, the preview stays pinned in
    /// view while a tab control has the focus, even after the page scrolled
    /// past it — and the focused control is still drawn and clickable.
    #[test]
    fn the_tab_preview_stays_in_view_on_short_terminals() {
        for (width, height) in [(120, 30), (80, 26), (80, 24)] {
            for focus in [
                SettingsModal::FOCUS_TAB_DIM,
                SettingsModal::FOCUS_TAB_POSITION,
                SettingsModal::FOCUS_TAB_SEPARATOR,
                SettingsModal::FOCUS_TAB_COLOUR,
            ] {
                let mut modal = SettingsModal::new(&Settings::default());
                modal.select_tab(SettingsTab::Appearance);
                modal.focus = focus;
                let (screen, hits) =
                    render_with_hits(&Modal::Settings(Box::new(modal)), width, height);
                let at = format!("{width}x{height} focus {focus}");
                assert!(screen.contains("7:yolo|myrepo:feature"), "{at}:\n{screen}");
                assert!(hits.iter().any(|(_, i, _)| *i == focus), "{at}:\n{screen}");
            }
        }
    }

    /// The Appearance page shows the tab controls after the spinner, in
    /// focus order, each clickable, with the preview above them.
    #[test]
    fn the_appearance_page_has_the_tab_controls_in_order() {
        let mut modal = SettingsModal::new(&Settings::default());
        modal.select_tab(SettingsTab::Appearance);
        let wrapped = Modal::Settings(Box::new(modal));
        let (screen, hits) = render_with_hits(&wrapped, 160, 80);
        let needles = [
            ("TAB PREVIEW", None),
            ("7:yolo|myrepo:feature", None),
            ("[x] Dim the tag", Some(SettingsModal::FOCUS_TAB_DIM)),
            ("◂ middle ▸", Some(SettingsModal::FOCUS_TAB_POSITION)),
            ("pipe |…", Some(SettingsModal::FOCUS_TAB_SEPARATOR)),
            ("blue (colour75)…", Some(SettingsModal::FOCUS_TAB_COLOUR)),
        ];
        let mut last = 0;
        for (needle, index) in needles {
            let (column, row) = cell_of(&screen, needle);
            assert!(row >= last, "{needle} out of order:\n{screen}");
            last = row;
            if let Some(index) = index {
                assert_eq!(index_at(&hits, (column, row)), Some(index), "{needle}");
            }
        }
        assert!(cell_of(&screen, "SPINNER SPEED").1 < cell_of(&screen, "TAB PREVIEW").1);
        assert!(
            screen.contains("The icon takes the separator's place"),
            "the position says what it does:\n{screen}"
        );
    }

    /// Help lines wrap at the box's width rather than being cut off.
    #[test]
    fn settings_help_lines_wrap_on_narrow_terminals() {
        let mut modal = SettingsModal::new(&Settings::default());
        modal.tab = SettingsTab::Appearance;
        // Tall enough for the whole page at full density, so the help lines
        // are drawn and wrapping is what is tested.
        let screen = render(&Modal::Settings(Box::new(modal)), 60, 80);
        let text: String = screen
            .lines()
            .map(|l| l.trim_matches(|c: char| c == '│' || c.is_whitespace()))
            .collect::<Vec<_>>()
            .join(" ");
        assert!(
            text.contains(
                "What a working Claude session shows in tabs, the title and the sidebar."
            ),
            "{screen}"
        );
    }

    /// The Terminal page previews the title with the real short hostname.
    #[test]
    fn the_terminal_page_previews_the_hostname() {
        let mut modal = SettingsModal::new(&Settings::default());
        modal.tab = SettingsTab::Terminal;
        modal.hostname = Some("BOX-7".into());
        let screen = render(&Modal::Settings(Box::new(modal)), 160, 40);
        assert!(screen.contains("forestui-forest (BOX-7)"), "{screen}");
    }
}
