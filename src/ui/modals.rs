//! Modal overlays: one centred box per open dialog.
//!
//! `src/modal.rs` owns the state and the keys; this file draws, and records
//! where every control landed so a click can be routed back to it. Controls are
//! laid out in focus-index order so the picture and the key handling cannot
//! drift apart — both sides name the same `FOCUS_*` constants on the modal
//! struct rather than repeating a number, so there is one place to change.

use crate::app::{App, Direction, HitTarget, ModalClick};
use crate::modal::{
    AddKind, AddRepositoryModal, AddWorktreeModal, ClaudeIntegrationModal, ConfirmModal,
    CreateFromIssueModal, CustomButtonsModal, EDITORS, EditButtonModal, Modal, RenameSessionModal,
    SPINNER, SettingsModal, SettingsTab, TabPickerKind, TabPickerModal, ThemePickerModal,
};
use crate::services::tmux_status as ts;
use crate::theme;
use crate::ui::widgets::{self, BUTTON_HEIGHT, TextInput};
use crate::util;
use ratatui::Frame;
use ratatui::layout::{Margin, Rect};
use ratatui::style::{Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::Paragraph;

/// Width of a normal modal — Textual's `.modal-container { width: 80 }`.
const WIDTH: u16 = 80;
/// Width of the two wide modals — Textual's `.modal-wide { width: 140 }`.
const WIDE: u16 = 140;
/// Branch-dropdown rows kept on screen — Textual's `OptionList { max-height: 10 }`.
const DROPDOWN_ROWS: usize = 10;
/// Rows the custom-button list may occupy before it starts scrolling.
const BUTTON_LIST_ROWS: usize = 15;
/// Rows one custom-button block takes: label, prefix, command.
const BUTTON_BLOCK: usize = 3;
/// Space between two controls sharing a row. Textual gave every button
/// `margin: 0 1` and then collapsed the pair, so neighbours sit one cell apart.
const GAP: u16 = 1;
/// Rows the box spends on chrome before any content: two borders, the two
/// `padding: 1 2` rows, the title, and `.modal-title { margin-bottom: 1 }`.
const CHROME: u16 = 6;

/// Where the controls of one modal landed: a rectangle and the focus index a
/// click inside it selects. The indices are the modal's own `FOCUS_*` constants,
/// which `Modal::set_focus` and `handle_key` also use — anything else would
/// focus one control and act on another.
pub type Hits = Vec<(Rect, usize, ModalClick)>;

pub fn draw(frame: &mut Frame, app: &mut App, area: Rect) {
    // Only the top of the stack is drawn: Settings → Custom Buttons → Edit
    // Button nests, and a half-covered parent behind the child is just noise.
    // Only the top is clickable either, for the same reason.
    let hovered = match app.hovered {
        Some(HitTarget::ModalControl { index, click }) => Some((index, click)),
        _ => None,
    };
    let hits = match app.modals.last() {
        Some(modal) => HOVERED.with(|cell| {
            cell.set(hovered);
            let hits = render_modal(frame, modal, area);
            cell.set(None);
            hits
        }),
        None => return,
    };
    for (rect, index, click) in hits {
        app.push_hit(rect, HitTarget::ModalControl { index, click });
    }
}

/// Draw one modal and report where its controls landed. Split out from [`draw`]
/// so tests can render a modal without standing up a whole [`App`].
pub fn render_modal(frame: &mut Frame, modal: &Modal, area: Rect) -> Hits {
    let mut hits = Hits::new();
    match modal {
        Modal::AddRepository(m) => add_repository(frame, m, area, &mut hits),
        Modal::AddWorktree(m) => add_worktree(frame, m, area, &mut hits),
        Modal::CreateFromIssue(m) => create_from_issue(frame, m, area, &mut hits),
        Modal::Settings(m) => settings(frame, m, area, &mut hits),
        Modal::CustomButtons(m) => custom_buttons(frame, m, area, &mut hits),
        Modal::EditButton(m) => edit_button(frame, m, area, &mut hits),
        Modal::ThemePicker(m) => theme_picker(frame, m, area, &mut hits),
        Modal::AgentPicker(m) => agent_picker(frame, m, area, &mut hits),
        Modal::TabPicker(m) => tab_picker(frame, m, area, &mut hits),
        Modal::ClaudeIntegration(m) => claude_integration(frame, m, area, &mut hits),
        Modal::Confirm(m) => confirm(frame, m, area, &mut hits),
        Modal::RenameSession(m) => rename_session(frame, m, area, &mut hits),
    }
    hits
}

// ------------------------------------------------------------------- Layout

/// A top-down cursor over a modal's inner area.
///
/// Modals are a vertical stack of one- and three-row pieces, so a running `y`
/// beats a `Layout` with a constraint per element — and it puts the overflow
/// clamp in one place: once the box is full, the rest simply does not draw.
struct Column {
    area: Rect,
    y: u16,
}

impl Column {
    fn new(area: Rect) -> Self {
        Self { area, y: area.y }
    }

    fn remaining(&self) -> u16 {
        (self.area.y + self.area.height).saturating_sub(self.y)
    }

    /// Reserve `height` rows, or `None` once they no longer fit.
    fn take(&mut self, height: u16) -> Option<Rect> {
        if height == 0 || self.remaining() < height {
            return None;
        }
        let rect = Rect {
            x: self.area.x,
            y: self.y,
            width: self.area.width,
            height,
        };
        self.y += height;
        Some(rect)
    }

    fn gap(&mut self) {
        let _ = self.take(1);
    }

    fn line(&mut self, frame: &mut Frame, line: Line) {
        if let Some(rect) = self.take(1) {
            frame.render_widget(Paragraph::new(line), rect);
        }
    }

    /// A line whose whole row carries `style` — used for list selection, where
    /// the highlight has to run to the edge of the box. Both lists are pickable,
    /// so the whole row is the click target for `index`.
    fn row(
        &mut self,
        frame: &mut Frame,
        hits: &mut Hits,
        line: Line,
        style: Style,
        index: usize,
        row: usize,
    ) {
        if let Some(rect) = self.take(1) {
            frame.render_widget(Paragraph::new(line).style(style), rect);
            hits.push((rect, index, ModalClick::Row(row)));
        }
    }

    fn text(&mut self, frame: &mut Frame, text: impl Into<String>, style: Style) {
        self.line(frame, Line::from(Span::styled(text.into(), style)));
    }

    /// Text inputs draw their own border, so they are all-or-nothing.
    fn input(
        &mut self,
        frame: &mut Frame,
        hits: &mut Hits,
        input: &TextInput,
        focus: usize,
        index: usize,
    ) {
        if let Some(rect) = self.take(3) {
            input.render(frame, rect, focus == index);
            // Focus only: activating here would submit the whole dialog.
            hits.push((rect, index, ModalClick::Focus));
        }
    }

    /// Draw a row of controls left to right, recording where each one landed.
    /// `centre` groups them in the middle of the box, the way Textual's
    /// `.modal-buttons { align: center middle }` did with the dialog's buttons.
    fn controls(
        &mut self,
        frame: &mut Frame,
        hits: &mut Hits,
        controls: Vec<Control>,
        centre: bool,
    ) {
        // Boxing the buttons made every dialog several rows taller, and a
        // dialog is capped at the height of the terminal. Rather than let the
        // button row fall off the bottom — leaving a dialog that can only be
        // answered from the keyboard, with nothing on screen saying so — pin it
        // to the last three rows. The body above it loses those rows instead,
        // which is at least visible.
        let rect = match self.take(BUTTON_HEIGHT) {
            Some(rect) => rect,
            None => {
                let y = (self.area.y + self.area.height).saturating_sub(BUTTON_HEIGHT);
                self.y = self.area.y + self.area.height;
                let pinned = Rect {
                    x: self.area.x,
                    y,
                    width: self.area.width,
                    height: BUTTON_HEIGHT.min(self.area.height),
                };
                // Every row that overflows lands on this same strip, so an
                // earlier one is painted over by whatever comes after it.
                // Its hit regions have to go with it: a control nobody can see
                // must not answer a click, and the blank margin either side of
                // a centred button row is exactly where those stale regions
                // would still be sitting.
                hits.retain(|(recorded, _, _)| !recorded.intersects(pinned));
                pinned
            }
        };
        let total = controls
            .iter()
            .map(|(_, width, _, _)| width.saturating_add(GAP))
            .sum::<u16>()
            .saturating_sub(GAP);
        let indent = if centre {
            rect.width.saturating_sub(total) / 2
        } else {
            0
        };
        let right = rect.x + rect.width;
        let mut rows: [Vec<Span<'static>>; 3] = [Vec::new(), Vec::new(), Vec::new()];
        let mut x = rect.x.saturating_add(indent);
        for row in &mut rows {
            row.push(Span::raw(" ".repeat(indent as usize)));
        }
        for (control, width, index, click) in controls {
            // A control the box is too narrow to show must not be clickable.
            let visible = width.min(right.saturating_sub(x));
            if visible > 0 {
                hits.push((
                    Rect {
                        x,
                        y: rect.y,
                        width: visible,
                        height: BUTTON_HEIGHT,
                    },
                    index,
                    click,
                ));
            }
            for (row, spans) in rows.iter_mut().zip(control) {
                row.extend(spans);
                row.push(Span::raw(" ".repeat(GAP as usize)));
            }
            x = x.saturating_add(width).saturating_add(GAP);
        }
        frame.render_widget(Paragraph::new(rows.map(Line::from).to_vec()), rect);
    }
}

/// Draw the dialog box and return a column over its content.
///
/// Textual gave `.modal-container` `padding: 1 2` and put the title in a label
/// on the first content row — never in the border — followed by the blank row
/// `.modal-title { margin-bottom: 1 }` left behind. The leading space is the
/// one the Python labels carried literally (`Label(" Add Repository")`).
fn dialog(frame: &mut Frame, rect: Rect, title: &str, style: Style) -> Column {
    // `.modal-container { background: $bg-elevated; border: solid $border }` —
    // the box is raised off the page and its border is the resting colour, not
    // the focus accent. A dialog is always the focused thing, so an accent
    // border says nothing and competes with the button that does have one.
    let inner = widgets::framed(frame, rect, "").inner(Margin::new(2, 1));
    let mut column = Column::new(inner);
    column.text(frame, format!(" {title}"), style);
    column.gap();
    column
}

// ------------------------------------------------------------------ Controls

/// One piece of a control row: its three rows of spans, how wide it renders,
/// the focus index a click selects, and what that click does. Every piece is
/// the same height so a row of them lines up.
type Control = ([Vec<Span<'static>>; 3], u16, usize, ModalClick);

/// A button, drawn as the bordered box Textual drew.
fn control(label: &str, focused: bool, variant: theme::Variant, index: usize) -> Control {
    boxed(label, focused, variant, true, index)
}

/// The greyed-out form of [`control`], for a button Textual would `disable`.
/// Built from the same box so neither the layout nor the click region moves
/// when the button becomes enabled.
fn disabled(label: &str, index: usize) -> Control {
    boxed(label, false, theme::Variant::Normal, false, index)
}

thread_local! {
    /// Focus index the pointer is over, and what a click there does, for the
    /// duration of one `draw`. The click tells apart targets that share an
    /// index — the Settings tabs are all the tab bar.
    ///
    /// Every control already resolves its own `focused` from its index, and
    /// hover is the same shape. Carrying it here rather than through all
    /// nineteen call sites keeps them readable; it is set and cleared inside a
    /// single synchronous `draw`, so nothing observes it between frames.
    static HOVERED: std::cell::Cell<Option<(usize, ModalClick)>> = const { std::cell::Cell::new(None) };
}

/// The shared body of [`control`] and [`disabled`]: the box, styled the way
/// `ui/detail.rs` styles its controls, so both panes read as one app.
fn boxed(
    label: &str,
    focused: bool,
    variant: theme::Variant,
    enabled: bool,
    index: usize,
) -> Control {
    // A disabled control must not light up under the pointer: an affordance
    // promising a click it will not honour is worse than none.
    let hovered = enabled && HOVERED.with(|cell| cell.get()).map(|(i, _)| i) == Some(index);
    let fill = theme::action_bg(variant, hovered);
    let border = theme::action_border(focused, variant, hovered);
    // A control that cannot run keeps its box, so neither the layout nor the
    // hit region shifts; only the label goes grey — except under the cursor,
    // which has to stay legible.
    let text = if enabled || focused {
        theme::action(focused, variant, hovered)
    } else {
        theme::muted().bg(fill)
    };
    (
        widgets::button_box(label, border.bg(fill), text),
        widgets::button_box_width(label),
        index,
        ModalClick::Activate,
    )
}

fn checkbox(label: &str, checked: bool, focused: bool, index: usize) -> Control {
    let mark = if checked { 'x' } else { ' ' };
    control(
        &format!("[{mark}] {label}"),
        focused,
        theme::Variant::Normal,
        index,
    )
}

/// A value Left/Right cycles through — the stand-in for Textual's `Select`.
fn cycle(value: &str, focused: bool, index: usize) -> Control {
    let (spans, width, index, _) = control(
        &format!("◂ {value} ▸"),
        focused,
        theme::Variant::Normal,
        index,
    );
    (spans, width, index, ModalClick::Cycle(Direction::Next))
}

/// One segment of a two-option row, which selects itself rather than toggling
/// the row. `direction` is the key that lands on this option: the pair reads as
/// Left for the first and Right for the second, both idempotent.
fn option(label: &str, active: bool, index: usize, direction: Direction) -> Control {
    let (spans, width, index, _) = control(label, active, theme::Variant::Normal, index);
    (spans, width, index, ModalClick::Cycle(direction))
}

/// A bare arrow beside a control, standing for the key that drives it. Clicking
/// one does what that key does, so it carries the control's index too. It is one
/// cell wide on all three rows, so the buttons after it stay aligned.
fn arrow(glyph: char, direction: Direction, focused: bool, index: usize) -> Control {
    let style = if focused {
        theme::accent()
    } else {
        theme::muted()
    };
    // The arrows stand for Left/Right, so clicking one cycles the value.
    (
        [
            vec![Span::raw(" ")],
            vec![Span::styled(glyph.to_string(), style)],
            vec![Span::raw(" ")],
        ],
        1,
        index,
        ModalClick::Cycle(direction),
    )
}

// ----------------------------------------------------------- Add repository

fn add_repository(frame: &mut Frame, modal: &AddRepositoryModal, area: Rect, hits: &mut Hits) {
    // Label, help, input, status, gap, buttons — plus the Name label and input
    // once the path is a workspace. No import checkbox: existing worktrees
    // are adopted by the reconcile scan, not a one-shot choice.
    let status = modal.evaluate();
    let workspace = status.kind == Some(AddKind::Workspace);
    let height = CHROME + 10 + if workspace { 4 } else { 0 };
    let rect = widgets::centered_rect(WIDTH, height, area);
    let mut column = dialog(frame, rect, "Add", theme::title());

    column.line(frame, widgets::section("Path"));
    column.text(
        frame,
        "A git folder becomes a repository; any other folder, a workspace.",
        theme::muted(),
    );
    column.input(
        frame,
        hits,
        &modal.path,
        modal.focus,
        AddRepositoryModal::FOCUS_PATH,
    );

    let style = if !status.valid && !status.message.is_empty() {
        theme::destructive()
    } else {
        theme::secondary()
    };
    column.text(frame, status.message.clone(), style);
    if workspace {
        column.line(frame, widgets::section("Workspace Name"));
        column.input(
            frame,
            hits,
            &modal.name,
            modal.focus,
            AddRepositoryModal::FOCUS_NAME,
        );
    }
    column.gap();
    let label = match status.kind {
        Some(AddKind::Repository) => "Add Repository",
        Some(AddKind::Workspace) => "Add Workspace",
        None => "Add",
    };
    column.controls(
        frame,
        hits,
        vec![
            control(
                label,
                modal.focus == AddRepositoryModal::FOCUS_ADD,
                theme::Variant::Primary,
                AddRepositoryModal::FOCUS_ADD,
            ),
            control(
                "Cancel",
                modal.focus == AddRepositoryModal::FOCUS_CANCEL,
                theme::Variant::Normal,
                AddRepositoryModal::FOCUS_CANCEL,
            ),
        ],
        true,
    );
}

// ------------------------------------------------------------- Add worktree

fn add_worktree(frame: &mut Frame, modal: &AddWorktreeModal, area: Rect, hits: &mut Hits) {
    let matches = modal.matches();
    // The dropdown only exists in existing-branch mode: a count line plus rows.
    let dropdown = if modal.new_branch {
        0
    } else {
        matches.len().min(DROPDOWN_ROWS) + 1
    };
    // Repo, label, input, preview, label, toggle, input, error, gap, buttons.
    let rect = widgets::centered_rect(WIDTH, CHROME + 18 + dropdown as u16, area);
    let mut column = dialog(frame, rect, "Add Worktree", theme::title());

    column.text(frame, format!("to {}", modal.repo_name), theme::secondary());
    column.line(frame, widgets::section("Worktree Name"));
    column.input(
        frame,
        hits,
        &modal.name,
        modal.focus,
        AddWorktreeModal::FOCUS_NAME,
    );

    let preview = modal
        .path_preview()
        .map(|path| format!(" {}", path.display()))
        .unwrap_or_default();
    column.text(frame, preview, theme::muted());

    column.line(frame, widgets::section("Branch"));
    // Left/Right switch modes here, so the arrows are literal: they light up
    // only while the toggle holds the focus. Each option *selects* itself
    // rather than toggling the row — Left is "New Branch" and Right is
    // "Existing" whichever is current, so clicking the option that is already
    // active does nothing instead of switching away from it.
    let mode = AddWorktreeModal::FOCUS_MODE;
    let toggle_focused = modal.focus == mode;
    column.controls(
        frame,
        hits,
        vec![
            arrow('◂', Direction::Previous, toggle_focused, mode),
            option("New Branch", modal.new_branch, mode, Direction::Previous),
            option("Existing", !modal.new_branch, mode, Direction::Next),
            arrow('▸', Direction::Next, toggle_focused, mode),
        ],
        false,
    );

    // One input slot either way; only which TextInput fills it depends on
    // the mode.
    let branch_input = if modal.new_branch {
        &modal.branch
    } else {
        &modal.search
    };
    column.input(
        frame,
        hits,
        branch_input,
        modal.focus,
        AddWorktreeModal::FOCUS_BRANCH,
    );
    if !modal.new_branch {
        let query = modal.search.value();
        column.text(
            frame,
            match_count(query, matches.len(), modal.branches.len()),
            theme::muted(),
        );

        // Leave room for the error line, the gap and the buttons below the list.
        let space = column.remaining().saturating_sub(2 + BUTTON_HEIGHT) as usize;
        let visible = DROPDOWN_ROWS.min(space);
        let first = modal.search_index.saturating_sub(visible.saturating_sub(1));
        // The list is one focus stop, so every row carries the same index.
        let results = AddWorktreeModal::FOCUS_RESULTS;
        let focused = modal.focus == results;
        for (offset, (branch, _)) in matches.iter().skip(first).take(visible).enumerate() {
            let selected = first + offset == modal.search_index;
            let style = match (selected, focused) {
                (true, true) => theme::cursor(),
                (true, false) => theme::cursor_unfocused(),
                (false, _) => theme::primary(),
            };
            column.row(
                frame,
                hits,
                branch_line(branch, query, style),
                style,
                results,
                first + offset,
            );
        }
    }

    column.text(frame, modal.error.clone(), theme::destructive());
    column.gap();

    // Create and Cancel close the ring, so their indices follow the mode.
    let create = modal.create_index();
    let cancel = modal.cancel_index();
    let create_control = if modal.can_create() {
        control(
            "Create Worktree",
            modal.focus == create,
            theme::Variant::Primary,
            create,
        )
    } else {
        disabled("Create Worktree", create)
    };
    column.controls(
        frame,
        hits,
        vec![
            create_control,
            control(
                "Cancel",
                modal.focus == cancel,
                theme::Variant::Normal,
                cancel,
            ),
        ],
        true,
    );
}

/// The dropdown's count line, worded exactly as `branch_search.py` worded it.
fn match_count(query: &str, shown: usize, total: usize) -> String {
    if query.trim().is_empty() {
        if shown < total {
            format!("{shown} of {total} branches")
        } else {
            format!("{total} branches")
        }
    } else if shown == 0 {
        "No matches".to_string()
    } else if shown == 1 {
        "1 match".to_string()
    } else {
        format!("{shown} matches")
    }
}

/// One dropdown row with the literal query run highlighted, as Rich did.
fn branch_line(branch: &str, query: &str, style: Style) -> Line<'static> {
    let mut spans = vec![Span::styled(" ", style)];
    // The offsets come from a lowercased copy, so they can land mid-character
    // for exotic casing; fall back to a plain row rather than panicking.
    match util::highlight_range(query, branch)
        .filter(|(start, end)| branch.is_char_boundary(*start) && branch.is_char_boundary(*end))
    {
        Some((start, end)) => {
            spans.push(Span::styled(branch[..start].to_string(), style));
            spans.push(Span::styled(
                branch[start..end].to_string(),
                style.add_modifier(Modifier::BOLD | Modifier::REVERSED),
            ));
            spans.push(Span::styled(branch[end..].to_string(), style));
        }
        None => spans.push(Span::styled(branch.to_string(), style)),
    }
    Line::from(spans)
}

// -------------------------------------------------------- Create from issue

fn create_from_issue(frame: &mut Frame, modal: &CreateFromIssueModal, area: Rect, hits: &mut Hits) {
    // Issue, three labelled fields with a hint each, fetch, checkbox, gap, buttons.
    let rect = widgets::centered_rect(WIDTH, CHROME + 25, area);
    let title = format!("Create Worktree from Issue #{}", modal.issue_number);
    let mut column = dialog(frame, rect, &title, theme::title());

    column.text(frame, modal.issue_title.clone(), theme::muted());

    column.line(frame, widgets::section("Worktree Name"));
    column.input(
        frame,
        hits,
        &modal.name,
        modal.focus,
        CreateFromIssueModal::FOCUS_NAME,
    );
    column.text(
        frame,
        format!("Path: {}", modal.path_preview().display()),
        theme::muted(),
    );

    column.line(frame, widgets::section("Branch Name"));
    column.input(
        frame,
        hits,
        &modal.branch,
        modal.focus,
        CreateFromIssueModal::FOCUS_BRANCH,
    );

    column.line(frame, widgets::section("Base Branch"));
    column.input(
        frame,
        hits,
        &modal.base_branch,
        modal.focus,
        CreateFromIssueModal::FOCUS_BASE,
    );
    // The completion the Textual suggester used to ghost inside the input.
    // Right accepts it, so say so; the row is always reserved to stop the
    // controls below jumping as the user types.
    let hint = match modal.base_suggestion() {
        Some(suggestion) if suggestion != modal.base_branch.value() => {
            format!(" {suggestion}  (→ accepts)")
        }
        _ => String::new(),
    };
    column.text(frame, hint, theme::muted());

    let fetch = if modal.is_fetching {
        SPINNER[modal.spinner_index % SPINNER.len()].to_string()
    } else {
        "Fetch".to_string()
    };
    column.controls(
        frame,
        hits,
        vec![control(
            &fetch,
            modal.focus == CreateFromIssueModal::FOCUS_FETCH,
            theme::Variant::Normal,
            CreateFromIssueModal::FOCUS_FETCH,
        )],
        false,
    );
    column.controls(
        frame,
        hits,
        vec![checkbox(
            "Pull repo before creating",
            modal.pull_first,
            modal.focus == CreateFromIssueModal::FOCUS_PULL,
            CreateFromIssueModal::FOCUS_PULL,
        )],
        false,
    );
    column.gap();

    let create = if modal.can_create() {
        control(
            "Create",
            modal.focus == CreateFromIssueModal::FOCUS_CREATE,
            theme::Variant::Primary,
            CreateFromIssueModal::FOCUS_CREATE,
        )
    } else {
        disabled("Create", CreateFromIssueModal::FOCUS_CREATE)
    };
    column.controls(
        frame,
        hits,
        vec![
            create,
            control(
                "Cancel",
                modal.focus == CreateFromIssueModal::FOCUS_CANCEL,
                theme::Variant::Normal,
                CreateFromIssueModal::FOCUS_CANCEL,
            ),
        ],
        true,
    );
}

// ------------------------------------------------------------------ Settings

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
            let auto = if modal.claude_plugin_opted_out {
                "Not installed by itself: you removed it."
            } else {
                "forestui installs and updates it by itself."
            };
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

fn settings(frame: &mut Frame, modal: &SettingsModal, area: Rect, hits: &mut Hits) {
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
    match ts::SEPARATORS.iter().find(|(_, value)| *value == separator) {
        Some((label, " ")) => label.to_string(),
        Some((label, value)) => format!("{label} {value}"),
        None => format!("custom {separator}"),
    }
}

/// A separator colour as Settings names it.
fn colour_label(colour: &str) -> String {
    match ts::SEPARATOR_COLOURS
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

// ------------------------------------------------------------ Custom buttons

fn custom_buttons(frame: &mut Frame, modal: &CustomButtonsModal, area: Rect, hits: &mut Hits) {
    let list_rows = if modal.buttons.is_empty() {
        1
    } else {
        (modal.buttons.len() * BUTTON_BLOCK).min(BUTTON_LIST_ROWS)
    };
    // Intro, gap, the list, gap, help footer.
    let rect = widgets::centered_rect(WIDE, CHROME + list_rows as u16 + 4, area);
    let mut column = dialog(frame, rect, "Custom Claude Buttons", theme::title());

    column.text(
        frame,
        "Order here matches display order in the Claude section.",
        theme::muted(),
    );
    column.gap();

    if modal.buttons.is_empty() {
        column.text(frame, "No buttons yet. Press a to add.", theme::muted());
    } else {
        // Leave the gap and the help footer their rows before filling the list.
        let space = column.remaining().saturating_sub(2) as usize;
        let visible = (space / BUTTON_BLOCK).max(1);
        let first = modal.selected.saturating_sub(visible.saturating_sub(1));
        for (offset, entry) in modal.buttons.iter().skip(first).take(visible).enumerate() {
            let index = first + offset;
            let selected = index == modal.selected;
            let style = if selected {
                theme::cursor()
            } else {
                theme::primary()
            };
            let marker = if selected { "▸" } else { " " };
            let yolo = if entry.is_yolo_style() { " (YOLO)" } else { "" };
            column.row(
                frame,
                hits,
                Line::from(Span::styled(
                    format!("{marker} {}{yolo}", entry.label),
                    style,
                )),
                style,
                index,
                index,
            );
            // The whole three-row block picks the entry, so its description
            // rows are click targets for the same index.
            column.row(
                frame,
                hits,
                Line::from(format!("   tag: {}", entry.prefix)),
                theme::muted(),
                index,
                index,
            );
            column.row(
                frame,
                hits,
                Line::from(format!("   $ {}", entry.command)),
                theme::muted(),
                index,
                index,
            );
        }
    }

    column.gap();
    column.text(
        frame,
        "a add · e/Enter edit · d delete · K/J move · s save · Esc cancel",
        theme::muted(),
    );
}

// -------------------------------------------------------------- Edit button

fn edit_button(frame: &mut Frame, modal: &EditButtonModal, area: Rect, hits: &mut Hits) {
    // Three labelled fields with a hint each, the error line, gap, buttons.
    let rect = widgets::centered_rect(WIDTH, CHROME + 20, area);
    let mut column = dialog(frame, rect, modal.title(), theme::title());

    column.line(frame, widgets::section("LABEL"));
    column.input(
        frame,
        hits,
        &modal.label,
        modal.focus,
        EditButtonModal::FOCUS_LABEL,
    );
    column.text(
        frame,
        "Shown on the button, next to Claude and YOLO",
        theme::muted(),
    );

    column.line(frame, widgets::section("TAB TAG"));
    column.input(
        frame,
        hits,
        &modal.prefix,
        modal.focus,
        EditButtonModal::FOCUS_PREFIX,
    );
    column.text(
        frame,
        "Drawn dimmed in the tab before the window name, never part of the name. From the label until edited.",
        theme::muted(),
    );

    column.line(frame, widgets::section("COMMAND"));
    column.input(
        frame,
        hits,
        &modal.command,
        modal.focus,
        EditButtonModal::FOCUS_COMMAND,
    );
    column.text(
        frame,
        "Run as-is, with the window name (or resume id) appended.",
        theme::muted(),
    );

    column.text(frame, modal.error.clone(), theme::destructive());
    column.gap();
    column.controls(
        frame,
        hits,
        vec![
            control(
                "Save",
                modal.focus == EditButtonModal::FOCUS_SAVE,
                theme::Variant::Primary,
                EditButtonModal::FOCUS_SAVE,
            ),
            control(
                "Cancel",
                modal.focus == EditButtonModal::FOCUS_CANCEL,
                theme::Variant::Normal,
                EditButtonModal::FOCUS_CANCEL,
            ),
        ],
        true,
    );
}

// -------------------------------------------------------------- Agent pickers

fn agent_picker(
    frame: &mut Frame,
    modal: &crate::modal::AgentPickerModal,
    area: Rect,
    hits: &mut Hits,
) {
    use crate::agent_status::{Indicator, SPEEDS_MS, SPINNERS, frame_at, spinner};
    use crate::modal::AgentPickerKind;

    let rows = modal.len();
    let title = match modal.kind {
        AgentPickerKind::Style => "Spinner Style",
        AgentPickerKind::Speed => "Spinner Speed",
    };
    let rect = widgets::centered_rect(48, CHROME + rows as u16 + 2, area);
    let mut column = dialog(frame, rect, title, theme::title());
    let now = crate::util::epoch_ms();

    for row in 0..rows {
        let Some(line_rect) = column.take(1) else {
            break;
        };
        // Every row animates with its own candidate, so the list compares
        // the options side by side as they will actually move.
        let (candidate, speed, label, strip) = match modal.kind {
            AgentPickerKind::Style => {
                let candidate = &SPINNERS[row];
                (
                    candidate,
                    modal.speed_ms,
                    candidate.name.to_string(),
                    candidate.frames.concat(),
                )
            }
            AgentPickerKind::Speed => {
                let candidate = spinner(modal.spinner);
                (
                    candidate,
                    SPEEDS_MS[row],
                    format!("{} ms", SPEEDS_MS[row]),
                    String::new(),
                )
            }
        };
        let glyph = Indicator::Working.glyph(candidate, frame_at(now, speed));
        let selected = row == modal.index;
        let row_style = if selected {
            theme::cursor()
        } else {
            theme::secondary()
        };
        let width = (line_rect.width as usize).saturating_sub(7);
        let text = if strip.is_empty() {
            format!("{label:<width$}")
        } else {
            let pad = width.saturating_sub(strip.chars().count() + 1);
            format!("{label:<pad$} {strip}")
        };
        let line = Line::from(vec![
            Span::styled(if selected { " ▸ " } else { "   " }.to_string(), row_style),
            Span::styled(glyph.to_string(), row_style.fg(theme::active().warning)),
            Span::styled("  ", row_style),
            Span::styled(text, row_style),
        ]);
        frame.render_widget(Paragraph::new(line), line_rect);
        hits.push((line_rect, row, ModalClick::Activate));
    }
    column.gap();
    column.text(
        frame,
        "↑/↓ choose · Enter apply · Esc cancel",
        theme::muted(),
    );
}

// ---------------------------------------------------------------- Tab picker

fn tab_picker(frame: &mut Frame, modal: &TabPickerModal, area: Rect, hits: &mut Hits) {
    let presets = modal.kind.presets();
    let title = match modal.kind {
        TabPickerKind::Separator => "Tab Separator",
        TabPickerKind::Colour => "Tab Separator Colour",
    };
    // The rows, the custom input and its error line, a gap, the help.
    let rect = widgets::centered_rect(52, CHROME + modal.len() as u16 + 3 + 1 + 1 + 1, area);
    let mut column = dialog(frame, rect, title, theme::title());
    let on_custom = modal.index == modal.custom_row();
    // Each row draws its candidate the way the tab would: a separator in the
    // chosen colour, a colour on the chosen separator (a bar when that is a
    // blank, which no colour would show).
    let sample = |value: &str| -> (String, Option<ratatui::style::Color>) {
        match modal.kind {
            TabPickerKind::Separator => (value.to_string(), theme::tmux_colour(&modal.colour)),
            TabPickerKind::Colour => {
                let shown = if modal.separator == " " {
                    "|"
                } else {
                    modal.separator.as_str()
                };
                (shown.to_string(), theme::tmux_colour(value))
            }
        }
    };
    let custom_value = modal.custom.value();
    let rows = presets
        .iter()
        .map(|(label, value)| (label.to_string(), Some(value.to_string())))
        .chain(std::iter::once((
            "custom…".to_string(),
            modal
                .kind
                .error(custom_value)
                .is_none()
                .then(|| custom_value.to_string()),
        )));
    for (row, (label, value)) in rows.enumerate() {
        let Some(line_rect) = column.take(1) else {
            break;
        };
        let selected = row == modal.index;
        let row_style = if selected {
            theme::cursor()
        } else {
            theme::secondary()
        };
        let width = (line_rect.width as usize).saturating_sub(6);
        let mut spans = vec![
            Span::styled(if selected { " ▸ " } else { "   " }.to_string(), row_style),
            Span::styled(format!("{label:<width$}"), row_style),
        ];
        if let Some(value) = value {
            let (text, colour) = sample(&value);
            spans.push(Span::styled(
                text,
                colour.map_or(row_style, |c| row_style.fg(c)),
            ));
        }
        frame.render_widget(Paragraph::new(Line::from(spans)), line_rect);
        // A preset row commits on click, as Enter does; the custom row only
        // takes the focus — committing it would submit whatever the input
        // holds before anything was typed.
        let click = if row == modal.custom_row() {
            ModalClick::Focus
        } else {
            ModalClick::Activate
        };
        hits.push((line_rect, row, click));
    }
    if let Some(input_rect) = column.take(3) {
        modal.custom.render(frame, input_rect, on_custom);
        hits.push((input_rect, modal.custom_row(), ModalClick::Focus));
    }
    column.text(frame, modal.error.clone(), theme::destructive());
    column.gap();
    column.text(
        frame,
        "↑/↓ choose · Enter apply · Esc cancel",
        theme::muted(),
    );
}

// -------------------------------------------------------------- Theme picker

/// Theme rows kept on screen at once; the list scrolls around the highlight.
const THEME_ROWS: usize = 14;

fn theme_picker(frame: &mut Frame, modal: &ThemePickerModal, area: Rect, hits: &mut Hits) {
    let themes = crate::theme::THEMES;
    // Deliberately narrow: the app behind the dialog is the preview, so the
    // dialog covers as little of it as a readable list allows.
    let rect = widgets::centered_rect(44, CHROME + THEME_ROWS.min(themes.len()) as u16 + 2, area);
    let mut column = dialog(frame, rect, "Theme", theme::title());

    // The window is sized from the rows that actually fit — `centered_rect`
    // clamps the dialog on a short terminal, and a window computed from the
    // ideal height would scroll the highlighted row right out of the box.
    let rows = (column.remaining().saturating_sub(2) as usize)
        .min(THEME_ROWS)
        .min(themes.len())
        .max(1);

    // Keep the highlight centred while the window stays inside the list.
    let first = modal
        .index
        .saturating_sub(rows / 2)
        .min(themes.len().saturating_sub(rows));

    for (row, candidate) in themes.iter().enumerate().skip(first).take(rows) {
        let Some(line_rect) = column.take(1) else {
            break;
        };
        let selected = row == modal.index;
        let row_style = if selected {
            theme::cursor()
        } else {
            theme::secondary()
        };
        // The swatch shows each candidate's accent without applying it, so the
        // list itself hints at what a row would look like before it is chosen.
        let swatch_style = row_style.fg(candidate.accent);
        let name = format!(
            "{:<width$}",
            candidate.name,
            width = (line_rect.width as usize).saturating_sub(5)
        );
        let line = Line::from(vec![
            Span::styled(if selected { " ▸ " } else { "   " }.to_string(), row_style),
            Span::styled("●", swatch_style),
            Span::styled(" ", row_style),
            Span::styled(name, row_style),
        ]);
        frame.render_widget(Paragraph::new(line), line_rect);
        // A click selects the row — which previews it — and commits, the way
        // Enter does from the keyboard.
        hits.push((line_rect, row, ModalClick::Activate));
    }
    column.gap();
    column.text(
        frame,
        "↑/↓ preview · Enter apply · Esc revert",
        theme::muted(),
    );
}

// -------------------------------------------------- Claude Code integration

fn claude_integration(
    frame: &mut Frame,
    modal: &ClaudeIntegrationModal,
    area: Rect,
    hits: &mut Hits,
) {
    use crate::services::claude_plugin::{self, Status};

    let names = claude_plugin::asset_names();
    let drifted = match &modal.status {
        Status::Drifted(files) => files.len(),
        _ => 0,
    };
    let height = CHROME
        + 14
        + names.len() as u16
        + drifted as u16
        + modal.message.is_some() as u16
        + if claude_plugin::jq_available() { 0 } else { 3 };
    let rect = widgets::centered_rect(WIDTH, height, area);
    let mut column = dialog(frame, rect, "Claude Integration", theme::primary());

    column.text(
        frame,
        "Keeps each session and its tmux tab under one name (rename either and".to_string(),
        theme::secondary(),
    );
    column.text(
        frame,
        "the other follows), and reports where every session is running, so".to_string(),
        theme::secondary(),
    );
    column.text(
        frame,
        "cards show live badges even for sessions started outside forestui.".to_string(),
        theme::secondary(),
    );
    column.gap();
    column.text(frame, modal.status.label(), theme::primary());
    if let Status::Drifted(files) = &modal.status {
        for file in files {
            column.text(frame, format!("  edited: {file}"), theme::muted());
        }
    }
    if let Some(message) = &modal.message {
        column.text(frame, message.clone(), theme::muted());
    }
    column.gap();
    // Said plainly, because "installs a plugin" is the part that deserves to
    // be specific: this writes one directory and nothing else.
    column.text(
        frame,
        "Installs a Claude Code plugin. Your settings.json is not touched.".to_string(),
        theme::secondary(),
    );
    // `~` rather than the absolute home, which is the half that pushes the
    // interesting end of the path off the dialog.
    let home = crate::util::home_dir();
    let dir = claude_plugin::plugin_dir();
    let shown = match dir.strip_prefix(&home) {
        Ok(rest) => format!("~/{}", rest.display()),
        Err(_) => dir.display().to_string(),
    };
    column.text(frame, format!("  {shown}/"), theme::muted());
    for name in &names {
        column.text(frame, format!("    {name}"), theme::muted());
    }
    if !claude_plugin::jq_available() {
        column.gap();
        column.text(
            frame,
            "jq is not on PATH. The hook reads the session's own name with it,".to_string(),
            theme::destructive(),
        );
        column.text(
            frame,
            "so until jq is installed this does nothing at all.".to_string(),
            theme::destructive(),
        );
    }
    column.gap();

    let controls: Vec<_> = modal
        .actions()
        .iter()
        .enumerate()
        .map(|(index, action)| {
            let variant = if action.is_destructive() {
                theme::Variant::Destructive
            } else {
                theme::Variant::Normal
            };
            control(action.label(), modal.focus == index, variant, index)
        })
        .collect();
    column.controls(frame, hits, controls, true);
}

// ------------------------------------------------------------------ Confirm

// ----------------------------------------------------------- Rename session

fn rename_session(frame: &mut Frame, modal: &RenameSessionModal, area: Rect, hits: &mut Hits) {
    // Label, input, mechanism note, error, gap, buttons.
    let rect = widgets::centered_rect(WIDTH, CHROME + 10, area);
    let mut column = dialog(frame, rect, "Rename Session", theme::title());

    column.line(frame, widgets::section("Session Name"));
    column.input(
        frame,
        hits,
        &modal.name,
        modal.focus,
        RenameSessionModal::FOCUS_NAME,
    );

    // Say which mechanism will run, so a tab renaming itself (live) or the
    // rename waiting for the next prompt is never a surprise.
    let note = match &modal.live_window {
        Some((_, window_name)) => format!(
            "Live session: renames tmux window '{}' too",
            util::truncate(window_name, 30)
        ),
        None => "Stopped session: the name is written to its transcript".to_string(),
    };
    column.text(frame, note, theme::secondary());
    if modal.error.is_empty() {
        column.gap();
    } else {
        column.text(frame, modal.error.clone(), theme::destructive());
    }
    column.gap();
    column.controls(
        frame,
        hits,
        vec![
            control(
                "Save",
                modal.focus == RenameSessionModal::FOCUS_SAVE,
                theme::Variant::Primary,
                RenameSessionModal::FOCUS_SAVE,
            ),
            control(
                "Cancel",
                modal.focus == RenameSessionModal::FOCUS_CANCEL,
                theme::Variant::Normal,
                RenameSessionModal::FOCUS_CANCEL,
            ),
        ],
        true,
    );
}

fn confirm(frame: &mut Frame, modal: &ConfirmModal, area: Rect, hits: &mut Hits) {
    let message: Vec<&str> = modal.message.split('\n').collect();
    // The message, gap, buttons, gap, key hints.
    let rect = widgets::centered_rect(WIDTH, CHROME + message.len() as u16 + 6, area);
    // Python gave this one title `label-destructive`, so it reads as a warning.
    let mut column = dialog(frame, rect, &modal.title, theme::destructive());

    for line in message {
        column.text(frame, line.to_string(), theme::secondary());
    }
    column.gap();
    // `ConfirmModal::set_focus` reads 0 as Cancel and 1 as Delete.
    column.controls(
        frame,
        hits,
        vec![
            control("Cancel", !modal.confirm_focused, theme::Variant::Normal, 0),
            control(
                modal.action.confirm_label(),
                modal.confirm_focused,
                // "Switch" painted destructive-red would warn against the
                // safe choice — the colour follows what confirming does.
                if modal.action.is_destructive() {
                    theme::Variant::Destructive
                } else {
                    theme::Variant::Primary
                },
                1,
            ),
        ],
        true,
    );
    column.gap();
    column.text(frame, "y confirm · n / Esc cancel", theme::muted());
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::modal::{ConfirmAction, CustomButtonsModal};
    use crate::models::{CustomClaudeButton, GitHubIssue, Repository, Settings};
    use ratatui::Terminal;
    use ratatui::backend::TestBackend;
    use std::path::PathBuf;
    use uuid::Uuid;

    /// Render a modal into a fixed buffer, returning it as text (one row per
    /// line) alongside the clickable regions it recorded.
    fn render_with_hits(modal: &Modal, width: u16, height: u16) -> (String, Hits) {
        let mut terminal = Terminal::new(TestBackend::new(width, height)).expect("terminal");
        let mut hits = Hits::new();
        terminal
            .draw(|frame| hits = render_modal(frame, modal, frame.area()))
            .expect("draw");
        let buffer = terminal.backend().buffer().clone();
        let screen = (0..buffer.area.height)
            .map(|y| {
                (0..buffer.area.width)
                    .filter_map(|x| buffer.cell((x, y)).map(|cell| cell.symbol().to_string()))
                    .collect::<String>()
            })
            .collect::<Vec<_>>()
            .join("\n");
        (screen, hits)
    }

    fn render(modal: &Modal, width: u16, height: u16) -> String {
        render_with_hits(modal, width, height).0
    }

    /// The cell where `needle` starts on screen, as (column, row).
    fn cell_of(screen: &str, needle: &str) -> (u16, u16) {
        let (row, line) = screen
            .lines()
            .enumerate()
            .find(|(_, line)| line.contains(needle))
            .unwrap_or_else(|| panic!("{needle} missing from:\n{screen}"));
        let byte = line.find(needle).unwrap_or_default();
        // Columns are cells, not bytes: the pills and borders are multi-byte.
        let column = line[..byte].chars().count() as u16;
        (column, row as u16)
    }

    /// What a click on a cell does, resolved the way `App::hit_at` does.
    fn index_click(hits: &Hits, (column, row): (u16, u16)) -> Option<ModalClick> {
        hits.iter()
            .rev()
            .find(|(rect, _, _)| {
                column >= rect.x
                    && column < rect.x + rect.width
                    && row >= rect.y
                    && row < rect.y + rect.height
            })
            .map(|(_, _, click)| *click)
    }

    /// The focus index recorded for a cell, resolved the way `App::hit_at` does.
    fn index_at(hits: &Hits, (column, row): (u16, u16)) -> Option<usize> {
        hits.iter()
            .rev()
            .find(|(rect, _, _)| {
                column >= rect.x
                    && column < rect.x + rect.width
                    && row >= rect.y
                    && row < rect.y + rect.height
            })
            .map(|(_, index, _)| *index)
    }

    fn repo() -> Repository {
        Repository::new("demo".into(), "/tmp/demo".into())
    }

    fn worktree_modal(new_branch: bool) -> Modal {
        let mut modal = AddWorktreeModal::new(
            &repo(),
            vec!["main".into(), "feat/login".into(), "origin/main".into()],
            vec!["origin".into()],
            PathBuf::from("/forest"),
            "feat/".into(),
        );
        modal.new_branch = new_branch;
        Modal::AddWorktree(Box::new(modal))
    }

    fn issue() -> GitHubIssue {
        serde_json::from_str(
            r#"{"number":42,"title":"Fix login bug","state":"OPEN","url":"u",
                "createdAt":"2026-01-01T00:00:00Z","updatedAt":"2026-01-01T00:00:00Z",
                "author":{"login":"me"},"assignees":[],"labels":[]}"#,
        )
        .expect("issue fixture")
    }

    fn button(label: &str) -> CustomClaudeButton {
        CustomClaudeButton {
            label: label.into(),
            prefix: label.to_lowercase(),
            command: "claude --dangerously-skip-permissions".into(),
        }
    }

    fn every_modal() -> Vec<(Modal, &'static str)> {
        vec![
            (Modal::AddRepository(AddRepositoryModal::new()), "Add"),
            (worktree_modal(true), "Add Worktree"),
            (
                Modal::CreateFromIssue(Box::new(CreateFromIssueModal::new(
                    &repo(),
                    &issue(),
                    vec!["main".into()],
                    vec![],
                    PathBuf::from("/forest"),
                    "feat/",
                    "main",
                ))),
                "Create Worktree from Issue #42",
            ),
            (
                Modal::Settings(Box::new(SettingsModal::new(&Settings::default()))),
                "Settings",
            ),
            (
                Modal::ClaudeIntegration(ClaudeIntegrationModal::new()),
                "Claude Integration",
            ),
            (
                Modal::CustomButtons(CustomButtonsModal::new(vec![button("Opus")])),
                "Custom Claude Buttons",
            ),
            (
                Modal::EditButton(Box::new(EditButtonModal::new(None, &[], None))),
                "Add Button",
            ),
            (
                Modal::ThemePicker(crate::modal::ThemePickerModal::new()),
                "Theme",
            ),
            (
                Modal::Confirm(ConfirmModal::new(
                    "Delete Worktree",
                    "This cannot be undone.",
                    ConfirmAction::DeleteWorktree(Uuid::new_v4()),
                )),
                "Delete Worktree",
            ),
        ]
    }

    #[test]
    fn every_modal_renders_its_title() {
        for (modal, title) in every_modal() {
            let screen = render(&modal, 160, 40);
            assert!(screen.contains(title), "missing {title} in:\n{screen}");
        }
    }

    /// A dialog taller than the terminal must still show the row you act on.
    /// Boxing the buttons made every modal 6-10 rows taller, and an 80x24
    /// terminal is not unusual — dropping the button row there would leave a
    /// dialog you can only dismiss from the keyboard, with nothing on screen
    /// saying so.
    #[test]
    fn buttons_survive_a_short_terminal() {
        let mut checked = 0;
        for (modal, title) in every_modal() {
            // Not every dialog has a button row — the list editors drive
            // themselves from a key hint instead. Ask a roomy render which ones
            // do, so this cannot quietly pass by checking nothing. The dismiss
            // button is Cancel everywhere except the integration dialog, whose
            // actions apply as they are taken, leaving nothing to cancel.
            let roomy = render(&modal, 160, 40);
            let Some(dismiss) = ["Cancel", "Close"]
                .into_iter()
                .find(|label| roomy.contains(label))
            else {
                continue;
            };
            checked += 1;
            let (screen, hits) = render_with_hits(&modal, 80, 24);
            assert!(
                screen.contains(dismiss),
                "{title}: button row fell off an 80x24 terminal:\n{screen}"
            );
            let cell = cell_of(&screen, dismiss);
            assert!(
                index_at(&hits, cell).is_some(),
                "{title}: {dismiss} drawn but not clickable at 80x24:\n{screen}"
            );
        }
        assert!(checked >= 4, "expected several modals to have buttons");
    }

    /// The other half of the short-terminal contract: what is *not* drawn must
    /// not be clickable.
    ///
    /// Every row that overflows the dialog is pinned to the same three rows at
    /// the bottom, so each one is painted over by whatever is drawn after it.
    /// Their hit regions used to survive that, stacked on top of each other —
    /// an invisible control answering clicks from the margin around the row
    /// that replaced it. Two controls claiming one cell is the signature, and
    /// no dialog that fits has any business producing it either.
    #[test]
    fn controls_never_claim_the_same_cell_twice() {
        let mut checked = 0;
        for (modal, title) in every_modal() {
            for height in [8, 10, 12, 14, 24] {
                let (screen, hits) = render_with_hits(&modal, 80, height);
                checked += 1;

                for (a, first) in hits.iter().enumerate() {
                    for second in hits.iter().skip(a + 1) {
                        assert!(
                            !first.0.intersects(second.0),
                            "{title} at 80x{height}: focus {} and focus {} both \
                             claim {:?} ∩ {:?} — one of them is not on screen:\n{screen}",
                            first.1,
                            second.1,
                            first.0,
                            second.0
                        );
                    }
                }
            }
        }
        assert!(checked >= 20, "expected every modal at every height");
    }

    /// Clicking the mode option that is already active must not switch away
    /// from it. Both segments used to carry the row's Enter, which toggles.
    #[test]
    fn clicking_the_active_mode_option_keeps_it() {
        let modal = worktree_modal(true);
        let (screen, hits) = render_with_hits(&modal, 100, 30);

        let new_branch = index_click(&hits, cell_of(&screen, "New Branch"));
        let existing = index_click(&hits, cell_of(&screen, "Existing"));

        // Left selects "New Branch", Right selects "Existing" — the same key
        // whichever mode is current, so re-clicking the active one is a no-op.
        assert_eq!(
            new_branch,
            Some(ModalClick::Cycle(Direction::Previous)),
            "the New Branch pill does not select New Branch"
        );
        assert_eq!(
            existing,
            Some(ModalClick::Cycle(Direction::Next)),
            "the Existing pill does not select Existing"
        );
    }

    #[test]
    fn add_repository_shows_the_validation_message() {
        let dir = tempfile::tempdir().expect("tempdir");
        let mut modal = AddRepositoryModal::new();
        modal
            .path
            .set_value(dir.path().to_string_lossy().to_string());
        let screen = render(&Modal::AddRepository(modal), 100, 24);
        // A plain folder becomes a workspace, with its Name field shown.
        assert!(screen.contains("Adds a Workspace"), "{screen}");
        assert!(screen.contains("Workspace Name"), "{screen}");
        assert!(screen.contains("Add Workspace"), "{screen}");

        let git = tempfile::tempdir().expect("tempdir");
        std::fs::create_dir(git.path().join(".git")).expect("mkdir");
        let mut modal = AddRepositoryModal::new();
        modal
            .path
            .set_value(git.path().to_string_lossy().to_string());
        let screen = render(&Modal::AddRepository(modal), 100, 24);
        assert!(screen.contains("Adds a Repository"), "{screen}");
        assert!(!screen.contains("Workspace Name"), "{screen}");
        assert!(screen.contains("Add Repository"), "{screen}");
    }

    /// The Name field is a click target only while it is drawn.
    #[test]
    fn the_workspace_name_field_takes_clicks() {
        let dir = tempfile::tempdir().expect("tempdir");
        let mut modal = AddRepositoryModal::new();
        modal
            .path
            .set_value(dir.path().to_string_lossy().to_string());
        let folder = dir
            .path()
            .file_name()
            .map(|n| n.to_string_lossy().to_string())
            .unwrap_or_default();
        modal.name.set_value(folder.clone());
        let add = Modal::AddRepository(modal);
        let (screen, hits) = render_with_hits(&add, 100, 24);
        assert_eq!(
            index_at(&hits, cell_of(&screen, &folder[..folder.len().min(6)])),
            Some(AddRepositoryModal::FOCUS_PATH),
            "the path field shows the folder name first:\n{screen}"
        );
        let (column, row) = cell_of(&screen, "Workspace Name");
        assert_eq!(
            index_at(&hits, (column + 1, row + 2)),
            Some(AddRepositoryModal::FOCUS_NAME),
            "{screen}"
        );
    }

    #[test]
    fn add_worktree_dropdown_lists_matching_branches() {
        let Modal::AddWorktree(mut modal) = worktree_modal(false) else {
            panic!("wrong modal");
        };
        modal.search.set_value("main");
        modal.focus = AddWorktreeModal::FOCUS_RESULTS;
        let screen = render(&Modal::AddWorktree(modal), 100, 40);
        // Two of the three branches match "main", so the count line says so.
        assert!(screen.contains("2 matches"), "{screen}");
        assert!(screen.contains("origin/main"), "{screen}");
        assert!(screen.contains("Existing"), "{screen}");
    }

    #[test]
    fn add_worktree_counts_every_branch_with_an_empty_query() {
        let screen = render(&worktree_modal(false), 100, 40);
        assert!(screen.contains("3 branches"), "{screen}");
    }

    #[test]
    fn confirm_shows_the_message_and_both_choices() {
        let modal = Modal::Confirm(ConfirmModal::new(
            "Delete Worktree",
            "Remove wt-one?\nThis cannot be undone.",
            ConfirmAction::DeleteWorktree(Uuid::new_v4()),
        ));
        let screen = render(&modal, 100, 20);
        assert!(screen.contains("Remove wt-one?"), "{screen}");
        assert!(screen.contains("This cannot be undone."), "{screen}");
        assert!(screen.contains("Cancel"), "{screen}");
        assert!(screen.contains("Delete"), "{screen}");
        assert!(screen.contains("y confirm"), "{screen}");
    }

    #[test]
    fn custom_buttons_scroll_to_keep_the_selection_visible() {
        let mut modal = CustomButtonsModal::new(vec![
            button("Alpha"),
            button("Bravo"),
            button("Charlie"),
            button("Delta"),
        ]);
        modal.selected = 3;
        let screen = render(&Modal::CustomButtons(modal), 100, 14);
        assert!(screen.contains("Delta"), "{screen}");
        assert!(screen.contains("(YOLO)"), "{screen}");
        assert!(screen.contains("a add"), "{screen}");
    }

    #[test]
    fn a_tiny_area_clamps_instead_of_panicking() {
        for (modal, _) in every_modal() {
            render(&modal, 20, 6);
            render(&modal, 4, 2);
        }
    }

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
            text(ts::IconPosition::Middle),
            "7:yolo|myrepo:feature   7:yolo◓myrepo:feature   7:yolo✓myrepo:feature   7:yolo◓myrepo:feature*"
        );
        assert_eq!(
            text(ts::IconPosition::Start),
            "7:yolo|myrepo:feature   7:◓yolo|myrepo:feature   7:✓yolo|myrepo:feature   7:◓yolo|myrepo:feature*"
        );
        assert_eq!(
            text(ts::IconPosition::End),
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

    /// The pickers draw every preset and a custom input, record a click per
    /// row — a preset commits, the custom row only focuses — and show why a
    /// custom value is refused.
    #[test]
    fn the_tab_pickers_draw_presets_and_a_custom_input() {
        let settings = SettingsModal::new(&Settings::default());
        let mut picker = TabPickerModal::new(TabPickerKind::Separator, &settings);
        assert_eq!(picker.index, 1, "opens on the current preset (pipe)");
        picker.select(picker.custom_row());
        picker.error = "must be one character".into();
        let wrapped = Modal::TabPicker(Box::new(picker));
        let (screen, hits) = render_with_hits(&wrapped, 100, 40);
        for (label, _) in ts::SEPARATORS {
            assert!(screen.contains(label), "{label}:\n{screen}");
        }
        assert!(screen.contains("must be one character"), "{screen}");
        let at = cell_of(&screen, "heavy bar");
        assert_eq!(index_at(&hits, at), Some(3));
        assert_eq!(index_click(&hits, at), Some(ModalClick::Activate));
        let at = cell_of(&screen, "custom…");
        assert_eq!(index_click(&hits, at), Some(ModalClick::Focus));

        let colours = Modal::TabPicker(Box::new(TabPickerModal::new(
            TabPickerKind::Colour,
            &settings,
        )));
        let screen = render(&colours, 100, 40);
        for (label, _) in ts::SEPARATOR_COLOURS {
            assert!(screen.contains(label), "{label}:\n{screen}");
        }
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

    #[test]
    fn clicking_a_modal_control_maps_to_its_focus_index() {
        // Every index below is the constant the modal in `src/modal.rs` acts on;
        // a click that focused anything else would act on the wrong control.
        let pages: [(SettingsTab, Vec<(&str, usize)>); 4] = [
            (
                SettingsTab::General,
                vec![
                    ("│ ◂ Vim (tmux) ▸ │", SettingsModal::FOCUS_EDITOR),
                    ("│feat/", SettingsModal::FOCUS_PREFIX),
                ],
            ),
            (
                SettingsTab::Appearance,
                vec![
                    ("│ Forest Dark… │", SettingsModal::FOCUS_THEME),
                    ("Half circle…", SettingsModal::FOCUS_SPINNER),
                    ("│ 500 ms… │", SettingsModal::FOCUS_SPEED),
                ],
            ),
            (
                SettingsTab::Claude,
                vec![
                    (
                        "│ Manage Integration... │",
                        SettingsModal::FOCUS_INTEGRATION,
                    ),
                    (
                        "│ [x] Start sessions with Remote Control │",
                        SettingsModal::FOCUS_REMOTE_CONTROL,
                    ),
                    ("│ Manage Custom Buttons... │", SettingsModal::FOCUS_MANAGE),
                ],
            ),
            (
                SettingsTab::Terminal,
                vec![
                    (
                        "│ [x] Show hostname in title │",
                        SettingsModal::FOCUS_HOSTNAME,
                    ),
                    ("│ ◂ Auto ▸ │", SettingsModal::FOCUS_PROGRESS),
                ],
            ),
        ];
        let mut screen = String::new();
        let mut hits = Hits::new();
        for (tab, needles) in pages {
            let mut modal = SettingsModal::new(&Settings::default());
            modal.tab = tab;
            let settings = Modal::Settings(Box::new(modal));
            (screen, hits) = render_with_hits(&settings, 160, 40);
            let mut all = needles;
            // Short labels are padded out to Textual's `min-width: 10`.
            all.push(("│  Save  │", SettingsModal::FOCUS_SAVE));
            all.push(("│ Cancel │", SettingsModal::FOCUS_CANCEL));
            for (needle, index) in all {
                assert_eq!(
                    index_at(&hits, cell_of(&screen, needle)),
                    Some(index),
                    "{tab:?}: {needle} in:\n{screen}"
                );
            }
            // Every tab of the bar selects its own page.
            for (row, other) in SettingsTab::ALL.iter().enumerate() {
                let at = cell_of(&screen, &format!(" {} ", other.label()));
                assert_eq!(index_at(&hits, at), Some(SettingsModal::FOCUS_TABS));
                assert_eq!(index_click(&hits, at), Some(ModalClick::Row(row)));
            }
            // A plain 80-column terminal still shows each page's controls
            // whole. (Height is the scroll test's business.)
            let (narrow, narrow_hits) = render_with_hits(&settings, 80, 60);
            let Modal::Settings(m) = &settings else {
                unreachable!()
            };
            for index in m.tab.controls() {
                assert!(
                    narrow_hits.iter().any(|(_, i, _)| i == index),
                    "{tab:?}: control {index} not clickable at 80 columns:\n{narrow}"
                );
            }
        }

        // A button is three rows tall, and every one of them has to answer the
        // mouse — its border is part of the button.
        let (column, row) = cell_of(&screen, "│  Save  │");
        for offset in [-1i16, 0, 1] {
            let y = row.saturating_add_signed(offset);
            assert_eq!(
                index_at(&hits, (column, y)),
                Some(SettingsModal::FOCUS_SAVE),
                "row {y}:\n{screen}"
            );
        }

        let add = Modal::AddRepository(AddRepositoryModal::new());
        let (screen, hits) = render_with_hits(&add, 100, 20);
        for (needle, index) in [
            ("Enter path or paste", AddRepositoryModal::FOCUS_PATH),
            ("│  Add   │", AddRepositoryModal::FOCUS_ADD),
            ("│ Cancel │", AddRepositoryModal::FOCUS_CANCEL),
        ] {
            assert_eq!(
                index_at(&hits, cell_of(&screen, needle)),
                Some(index),
                "{needle} in:\n{screen}"
            );
        }
    }

    #[test]
    fn confirm_modal_records_cancel_and_delete() {
        let modal = Modal::Confirm(ConfirmModal::new(
            "Delete Worktree",
            "Remove wt-one?",
            ConfirmAction::DeleteWorktree(Uuid::new_v4()),
        ));
        let (screen, hits) = render_with_hits(&modal, 100, 20);
        // `Modal::set_focus` reads 0 as Cancel and 1 as the destructive choice.
        assert_eq!(
            index_at(&hits, cell_of(&screen, "│ Cancel │")),
            Some(0),
            "{screen}"
        );
        assert_eq!(
            index_at(&hits, cell_of(&screen, "│ Delete │")),
            Some(1),
            "{screen}"
        );
    }

    #[test]
    fn branch_rows_are_clickable() {
        let (screen, hits) = render_with_hits(&worktree_modal(false), 100, 40);
        // The dropdown is a single focus stop, so every visible row records a
        // region against the results-list index.
        let results = AddWorktreeModal::FOCUS_RESULTS;
        let rows = hits
            .iter()
            .filter(|(_, index, _)| *index == results)
            .count();
        assert_eq!(rows, 3, "one region per visible branch:\n{screen}");
        assert_eq!(
            index_at(&hits, cell_of(&screen, "origin/main")),
            Some(results),
            "{screen}"
        );
    }
}
