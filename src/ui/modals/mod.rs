//! Modal overlays: one centred box per open dialog.
//!
//! `src/modal/` owns the state and the keys, one file per dialog; the file of
//! the same name here draws it, and records where every control landed so a
//! click can be routed back to it. Controls are
//! laid out in focus-index order so the picture and the key handling cannot
//! drift apart — both sides name the same `FOCUS_*` constants on the modal
//! struct rather than repeating a number, so there is one place to change.

mod add_repository;
mod add_worktree;
mod agent_picker;
mod claude_integration;
mod confirm;
mod create_from_issue;
mod custom_buttons;
mod edit_button;
mod rename_session;
mod settings;
mod tab_picker;
mod theme_picker;

use crate::app::{App, Direction, HitTarget, ModalClick};
use crate::modal::Modal;
use crate::text_input::TextInput;
use crate::theme;
use crate::ui::widgets;
use crate::ui::widgets::BUTTON_HEIGHT;
use ratatui::Frame;
use ratatui::layout::{Margin, Rect};
use ratatui::style::Style;
use ratatui::text::{Line, Span};
use ratatui::widgets::Paragraph;

/// Width of a normal modal.
const WIDTH: u16 = 80;
/// Width of the two wide modals.
const WIDE: u16 = 140;
/// Space between two controls sharing a row.
const GAP: u16 = 1;
/// Rows the box spends on chrome before any content: two borders, the two
/// padding rows, the title, and the blank row under it.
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
    let hovered = match app.frame.hovered {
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
        Modal::AddRepository(m) => add_repository::draw(frame, m, area, &mut hits),
        Modal::AddWorktree(m) => add_worktree::draw(frame, m, area, &mut hits),
        Modal::CreateFromIssue(m) => create_from_issue::draw(frame, m, area, &mut hits),
        Modal::Settings(m) => settings::draw(frame, m, area, &mut hits),
        Modal::CustomButtons(m) => custom_buttons::draw(frame, m, area, &mut hits),
        Modal::EditButton(m) => edit_button::draw(frame, m, area, &mut hits),
        Modal::ThemePicker(m) => theme_picker::draw(frame, m, area, &mut hits),
        Modal::AgentPicker(m) => agent_picker::draw(frame, m, area, &mut hits),
        Modal::TabPicker(m) => tab_picker::draw(frame, m, area, &mut hits),
        Modal::ClaudeIntegration(m) => claude_integration::draw(frame, m, area, &mut hits),
        Modal::Confirm(m) => confirm::draw(frame, m, area, &mut hits),
        Modal::RenameSession(m) => rename_session::draw(frame, m, area, &mut hits),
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
            widgets::text_input(frame, input, rect, focus == index);
            // Focus only: activating here would submit the whole dialog.
            hits.push((rect, index, ModalClick::Focus));
        }
    }

    /// Draw a row of controls left to right, recording where each one landed.
    /// `centre` groups them in the middle of the box, for the dialog's
    /// own buttons.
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
/// The title goes on the first content row — never in the border — followed by
/// a blank row.
fn dialog(frame: &mut Frame, rect: Rect, title: &str, style: Style) -> Column {
    // The box is raised off the page and its border is the resting colour, not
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

/// A button, drawn as a bordered box.
fn control(label: &str, focused: bool, variant: theme::Variant, index: usize) -> Control {
    boxed(label, focused, variant, true, index)
}

/// The greyed-out form of [`control`], for a button that cannot be used yet.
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

/// A value Left/Right cycles through.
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

#[cfg(test)]
pub(super) mod test_support {
    use super::{Hits, render_modal};
    use crate::app::ModalClick;
    use crate::modal::{AddWorktreeModal, Modal};
    use crate::models::{CustomClaudeButton, GitHubIssue, Repository};
    use ratatui::Terminal;
    use ratatui::backend::TestBackend;
    use std::path::PathBuf;

    /// Render a modal into a fixed buffer, returning it as text (one row per
    /// line) alongside the clickable regions it recorded.
    pub fn render_with_hits(modal: &Modal, width: u16, height: u16) -> (String, Hits) {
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

    pub fn render(modal: &Modal, width: u16, height: u16) -> String {
        render_with_hits(modal, width, height).0
    }

    /// The cell where `needle` starts on screen, as (column, row).
    pub fn cell_of(screen: &str, needle: &str) -> (u16, u16) {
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
    pub fn index_click(hits: &Hits, (column, row): (u16, u16)) -> Option<ModalClick> {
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
    pub fn index_at(hits: &Hits, (column, row): (u16, u16)) -> Option<usize> {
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

    pub fn repo() -> Repository {
        Repository::new("demo".into(), "/tmp/demo".into())
    }

    pub fn worktree_modal(new_branch: bool) -> Modal {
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

    pub fn issue() -> GitHubIssue {
        serde_json::from_str(
            r#"{"number":42,"title":"Fix login bug","state":"OPEN","url":"u",
                "createdAt":"2026-01-01T00:00:00Z","updatedAt":"2026-01-01T00:00:00Z",
                "author":{"login":"me"},"assignees":[],"labels":[]}"#,
        )
        .expect("issue fixture")
    }

    pub fn button(label: &str) -> CustomClaudeButton {
        CustomClaudeButton {
            label: label.into(),
            prefix: label.to_lowercase(),
            command: "claude --dangerously-skip-permissions".into(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::test_support::*;
    use super::*;
    use crate::modal::SettingsTab;
    use crate::modal::{
        AddRepositoryModal, ClaudeIntegrationModal, ConfirmAction, ConfirmModal,
        CreateFromIssueModal, CustomButtonsModal, EditButtonModal, SettingsModal,
    };
    use crate::models::Settings;
    use std::path::PathBuf;
    use uuid::Uuid;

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

    #[test]
    fn a_tiny_area_clamps_instead_of_panicking() {
        for (modal, _) in every_modal() {
            render(&modal, 20, 6);
            render(&modal, 4, 2);
        }
    }

    #[test]
    fn clicking_a_modal_control_maps_to_its_focus_index() {
        // Every index below is the constant the modal in `src/modal/` acts on;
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
            // Short labels are padded out to the minimum button width.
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
}
