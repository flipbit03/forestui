//! Mouse input: hit testing, hover, wheel routing, and the scrollbar.
//!
//! Immediate mode keeps no widget tree, so there is nothing to ask "what is at
//! this cell?". Each frame the renderers record the rectangle of every
//! clickable thing via [`App::push_hit`], and clicks are resolved against that
//! list — last recorded wins, so a modal takes clicks from the panes it
//! covers.

use super::{App, DetailItem, Focus, SCROLL_STEP, SidebarRow};
use ratatui::layout::Rect;
use std::time::Instant;

/// Two presses on the divider this close together are a double-click.
const DOUBLE_CLICK: std::time::Duration = std::time::Duration::from_millis(400);

/// The narrowest the divider can be dragged to (issue #74 R12).
pub const SIDEBAR_MIN_WIDTH: u16 = 20;

/// The sidebar width actually drawn for a chosen `width` in a body `body`
/// columns wide: at least [`SIDEBAR_MIN_WIDTH`], at most half the body, and
/// always leaving the detail pane ten columns — a terminal too narrow for the
/// chosen width draws it narrower, without changing the choice.
pub fn sidebar_width_for(width: u16, body: u16) -> u16 {
    let half = (body / 2).max(SIDEBAR_MIN_WIDTH);
    width
        .clamp(SIDEBAR_MIN_WIDTH, half)
        .min(body.saturating_sub(10).max(1))
}

/// The sidebar's right border, and a drag of it under way.
#[derive(Debug)]
pub struct Divider {
    /// The sidebar width chosen by dragging (issue #74 R12), live while a drag
    /// is under way; `settings.sidebar_width` is what was last saved.
    pub width: u16,
    pub dragging: bool,
    /// The drag under way has moved the divider from where it was drawn: only
    /// then does its release save — a plain click on it must not save a width
    /// clamped by a narrow terminal.
    moved: bool,
    /// At the press: the width drawn and the width chosen. A release with no
    /// move puts the chosen one back, so widening the terminal later still
    /// brings it back.
    grab: Option<(u16, u16)>,
    /// When it was last pressed, to tell a double-click.
    pub(super) last_press: Option<Instant>,
}

impl Divider {
    pub(super) fn new(width: u16) -> Self {
        Self {
            width,
            dragging: false,
            moved: false,
            grab: None,
            last_press: None,
        }
    }

    /// The button went down on it, `drawn` columns from the left edge. `true`
    /// for a double-click, which puts the default width back for the caller to
    /// save.
    fn press(&mut self, drawn: u16) -> bool {
        let now = Instant::now();
        if self
            .last_press
            .is_some_and(|at| now.duration_since(at) <= DOUBLE_CLICK)
        {
            self.last_press = None;
            self.dragging = false;
            self.width = crate::models::DEFAULT_SIDEBAR_WIDTH;
            return true;
        }
        self.last_press = Some(now);
        self.dragging = true;
        self.moved = false;
        self.grab = Some((drawn, self.width));
        false
    }

    /// The pointer asks for `width`. Whether that changed anything.
    fn drag_to(&mut self, width: u16, drawn_now: u16) -> bool {
        // Moved means away from where it was *drawn*: on a terminal too
        // narrow for the chosen width, the divider sits short of it, and a
        // press there is not a choice of that clamped width.
        let drawn = self.grab.map_or(drawn_now, |(drawn, _)| drawn);
        if !self.moved && width == drawn {
            return false;
        }
        self.moved = true;
        let changed = width != self.width;
        self.width = width;
        changed
    }

    /// The button came up. Whether the width is the caller's to save.
    fn release(&mut self) -> bool {
        self.dragging = false;
        let grab = self.grab.take();
        if std::mem::take(&mut self.moved) {
            return true;
        }
        if let Some((_, chosen)) = grab {
            self.width = chosen;
        }
        false
    }
}

/// What the renderers recorded of the last frame: where things are, and which
/// of them answer the pointer.
#[derive(Debug, Default)]
pub struct Frame {
    /// Clickable regions, in drawing order.
    pub hits: Vec<Hit>,
    /// What the pointer is currently over, so controls can light up under it.
    pub hovered: Option<HitTarget>,
    /// Where the pointer last reported, so the hover can be re-resolved when
    /// the layout moves under a still pointer.
    pub(super) pointer: Option<(u16, u16)>,
    /// Where the two panes were drawn, so the wheel can be routed to whichever
    /// one the pointer is over rather than to whichever one has focus.
    pub sidebar: Rect,
    pub detail: Rect,
    /// Both panes together, for the divider's arithmetic.
    pub body: Rect,
}

/// Where the detail pane's scrollbar was drawn, and the arithmetic that maps
/// between a thumb position and a scroll offset.
///
/// Kept in one place because the renderer and the drag handler have to agree
/// exactly: a thumb that renders one row off from where the drag thinks it is
/// feels like the bar slipping out from under the pointer.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ScrollbarGeom {
    /// The full track, including the part the thumb is not covering.
    pub track: ratatui::layout::Rect,
    pub thumb: u16,
    /// Rows the top of the thumb can travel.
    pub travel: u16,
    pub max_offset: u16,
}

impl ScrollbarGeom {
    /// `None` when the content fits, which is also when no bar is drawn.
    pub fn new(track: ratatui::layout::Rect, total: u16) -> Option<Self> {
        let height = track.height;
        if height == 0 || total <= height {
            return None;
        }
        // At least one cell, so the thumb never vanishes on very long content.
        let thumb = ((u32::from(height) * u32::from(height)) / u32::from(total)).max(1) as u16;
        Some(Self {
            track,
            thumb,
            travel: height.saturating_sub(thumb),
            max_offset: total - height,
        })
    }

    /// Rounds to nearest rather than truncating. There are usually far more
    /// scroll positions than track rows, so truncating leaves the thumb a row
    /// behind the offset a drag just produced — the bar visibly lags the pointer
    /// and never quite reaches the bottom. Rounding makes this the exact inverse
    /// of [`Self::offset_at`] for every row of the track.
    pub fn thumb_top(&self, offset: u16) -> u16 {
        if self.max_offset == 0 {
            return 0;
        }
        let max = u32::from(self.max_offset);
        let scaled = u32::from(offset.min(self.max_offset)) * u32::from(self.travel);
        (((scaled + max / 2) / max) as u16).min(self.travel)
    }

    pub fn offset_at(&self, thumb_top: u16) -> u16 {
        if self.travel == 0 {
            return 0;
        }
        ((u32::from(thumb_top.min(self.travel)) * u32::from(self.max_offset))
            / u32::from(self.travel)) as u16
    }
}

/// Is this cell inside that rectangle?
fn contains(rect: ratatui::layout::Rect, column: u16, row: u16) -> bool {
    column >= rect.x
        && column < rect.x.saturating_add(rect.width)
        && row >= rect.y
        && row < rect.y.saturating_add(rect.height)
}

/// Something a mouse click can land on.
///
/// Immediate mode keeps no widget tree, so there is nothing to ask "what is at
/// this cell?". Each frame the renderers record the rectangle of every clickable
/// thing, and clicks are resolved against that list.
/// What clicking a modal control should do.
///
/// Not every control activates: a click that focuses a text field must not also
/// submit the modal, and clicking `◂ value ▸` should advance the value rather
/// than accept the dialog.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ModalClick {
    /// Buttons and checkboxes: focus, then activate.
    Activate,
    /// Text inputs: focus only.
    Focus,
    /// A `◂ value ▸` cycle: focus, then step one value in `Direction`. The
    /// glyphs stand for Left and Right, so a click on `◂` has to go back —
    /// sending Right for both made the left arrow a second right arrow.
    Cycle(Direction),
    /// A row of a list: focus the list and select that row.
    Row(usize),
}

/// Which way a [`ModalClick::Cycle`] steps.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Direction {
    Previous,
    Next,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HitTarget {
    SidebarRow(usize),
    /// The `▾`/`▸` twisty on a repository row, which folds it away without
    /// changing the selection.
    SidebarToggle(usize),
    DetailItem(usize),
    /// A key in the footer bar. Clicking one is the same as pressing it, so the
    /// character is carried rather than a resolved action.
    FooterKey(char),
    /// Focus index within the modal on top of the stack, and what a click does.
    ModalControl {
        index: usize,
        click: ModalClick,
    },
    /// The line between the sidebar and the detail pane: drag it to resize
    /// the sidebar, double-click it to reset the width (issue #74 R12).
    Divider,
    /// A notification toast. It does nothing when clicked, but it has to claim
    /// its cells: it is drawn *over* the detail pane, and without a region of
    /// its own the click lands on whichever control it covers — which is how a
    /// click on the toast could start a `--dangerously-skip-permissions`
    /// session from the card underneath.
    Notification,
}

#[derive(Debug, Clone, Copy)]
pub struct Hit {
    pub rect: ratatui::layout::Rect,
    pub target: HitTarget,
}

impl App {
    // -------------------------------------------------------------------- mouse

    /// Drop the previous frame's clickable regions. Called at the start of draw.
    pub fn clear_hits(&mut self) {
        self.frame.hits.clear();
    }

    pub fn push_hit(&mut self, rect: ratatui::layout::Rect, target: HitTarget) {
        self.frame.hits.push(Hit { rect, target });
    }

    /// Topmost target at a cell. Later hits win, so a modal drawn over the panes
    /// takes the click rather than whatever it covers.
    pub fn hit_at(&self, column: u16, row: u16) -> Option<HitTarget> {
        // `contains` saturates, so a region touching the terminal's far edge
        // cannot overflow `u16` and panic in a debug build.
        self.frame
            .hits
            .iter()
            .rev()
            .find(|hit| contains(hit.rect, column, row))
            .map(|hit| hit.target)
    }

    /// What the pointer at a cell may light up.
    fn hover_target(&self, column: u16, row: u16) -> Option<HitTarget> {
        let target = self.hit_at(column, row);
        // Under a modal only its own controls may light up. The pane hits are
        // still recorded, and over the theme picker the panes are even
        // *visible* (they are the preview) — a glowing button that swallows
        // its clicks would advertise a lie.
        match target {
            Some(HitTarget::ModalControl { .. }) | None => target,
            Some(_) if !self.modals.is_empty() => None,
            Some(_) => target,
        }
    }

    fn set_hovered(&mut self, target: Option<HitTarget>) {
        if target != self.frame.hovered {
            self.frame.hovered = target;
            self.redraw = true;
        }
    }

    /// Re-resolve the hover against the frame just drawn. A keyboard action
    /// can move what sits under a pointer that has not moved — Tab scrolling a
    /// Settings page, a list growing — and the highlight has to follow the
    /// cell, not the control that used to be there. Changing it asks for one
    /// more frame; an unchanged hover costs nothing.
    pub fn refresh_hover(&mut self) {
        if let Some((column, row)) = self.frame.pointer {
            self.set_hovered(self.hover_target(column, row));
        }
    }

    pub fn handle_mouse(&mut self, mouse: ratatui::crossterm::event::MouseEvent) {
        use ratatui::crossterm::event::{MouseButton, MouseEventKind};

        self.frame.pointer = Some((mouse.column, mouse.row));

        // A modal owns the pointer, not just the click. The panes behind it are
        // still drawn — and so still hit-testable — so without this the wheel
        // scrolls, and reselects, the sidebar underneath an open dialog, and a
        // dialog wide enough to cover the scrollbar track hands its presses to
        // the bar instead of to the control the user aimed at. Hover is
        // deliberately exempt: the hit list carries the modal's own controls,
        // and lighting them up is the point.
        let modal_open = !self.modals.is_empty();

        match mouse.kind {
            MouseEventKind::ScrollDown => {
                if let Some(crate::modal::Modal::ThemePicker(picker)) = self.modals.last_mut() {
                    // The picker's list is longer than its window and clicking
                    // a row commits — the wheel is the only mouse gesture that
                    // can browse (and live-preview) without choosing.
                    picker.step(1);
                    self.redraw = true;
                } else if !modal_open {
                    self.scroll_at(mouse.column, mouse.row, 1);
                }
                return;
            }
            MouseEventKind::ScrollUp => {
                if let Some(crate::modal::Modal::ThemePicker(picker)) = self.modals.last_mut() {
                    picker.step(-1);
                    self.redraw = true;
                } else if !modal_open {
                    self.scroll_at(mouse.column, mouse.row, -1);
                }
                return;
            }
            // Hover. The pointer crossing cells inside one control changes
            // nothing on screen, so only a change of target costs a repaint.
            MouseEventKind::Moved => {
                self.set_hovered(self.hover_target(mouse.column, mouse.row));
                return;
            }
            // Dragging the scrollbar. The pointer routinely leaves the track
            // mid-drag, so this is not gated on where it currently is — only on
            // a drag having started there.
            MouseEventKind::Drag(MouseButton::Left) => {
                if self.divider.dragging {
                    self.drag_divider(mouse.column);
                } else if !modal_open {
                    self.drag_scrollbar(mouse.row);
                }
                return;
            }
            // The release carries a position too, and it is often past the last
            // drag report — a quick flick ends with the button coming up several
            // rows beyond where the last motion landed. Applying it before
            // letting go means the thumb finishes where the pointer did.
            MouseEventKind::Up(MouseButton::Left) => {
                // Wherever the button comes up, the drag ends there — and the
                // width is saved once, now, not on every motion report.
                if self.divider.dragging {
                    self.drag_divider(mouse.column);
                    self.release_divider();
                    return;
                }
                if !modal_open {
                    self.drag_scrollbar(mouse.row);
                }
                self.pane.scroll_drag = None;
                return;
            }
            MouseEventKind::Down(MouseButton::Left) => {
                // A release that never arrived (the button let go outside
                // the terminal) must not leave the divider following every
                // later drag: the next press ends that drag where it stood.
                if self.divider.dragging {
                    self.release_divider();
                }
                if !modal_open && self.hit_at(mouse.column, mouse.row) == Some(HitTarget::Divider) {
                    self.grab_divider();
                    return;
                }
                if !modal_open && self.grab_scrollbar(mouse.column, mouse.row) {
                    return;
                }
            }
            _ => return,
        }

        let Some(target) = self.hit_at(mouse.column, mouse.row) else {
            return;
        };

        // A modal owns every click while it is open, including the ones that
        // land on the panes behind it.
        if !self.modals.is_empty() {
            if let HitTarget::ModalControl { index, click } = target {
                self.click_modal_control(index, click);
            }
            return;
        }

        match target {
            HitTarget::SidebarRow(index) => {
                self.focus = Focus::Sidebar;
                self.sidebar_index = index;
                self.select_current_row();
            }
            HitTarget::SidebarToggle(index) => self.toggle_collapsed(index),
            // Handled on the press itself, above.
            HitTarget::Divider => {}
            // Swallowed on purpose: the toast has no action, and the whole
            // point of recording it is that the control beneath does not run.
            HitTarget::Notification => {}
            HitTarget::DetailItem(index) => {
                // Resolve against the drawn snapshot, not a re-derived list: a
                // background event drained in this same batch can have grown
                // the live list, remapping this index onto a different control
                // than the one the click landed on. A disabled control keeps
                // its slot but a click on it is inert entirely — taking focus
                // would paint it with the full accent style, indistinguishable
                // from an enabled control that just ran.
                let Some((item, enabled)) = self.pane.drawn.get(index).cloned() else {
                    return;
                };
                if !enabled {
                    return;
                }
                self.focus = Focus::Detail;
                self.pane.index = index;
                self.pane.follow_focus = true;
                if let DetailItem::Action(action) = item {
                    self.run_action(action);
                }
            }
            HitTarget::FooterKey(key) => {
                // Run the binding directly rather than replaying a keystroke: a
                // focused rename field owns every printable key, so a replayed
                // click on `d Delete` was typed into the worktree name instead.
                self.run_binding(key);
            }
            HitTarget::ModalControl { .. } => {}
        }
    }

    /// A press on the divider: start dragging it — or, a second press within
    /// [`DOUBLE_CLICK`], put the width back to the default and save it.
    fn grab_divider(&mut self) {
        if self.divider.press(self.frame.sidebar.width) {
            self.save_sidebar_width();
        }
        self.redraw = true;
    }

    /// The divider follows the pointer: the sidebar ends at its column. The
    /// width is clamped as it will be drawn, so dragging past a limit holds
    /// the divider at the limit rather than letting it run ahead of the
    /// pointer's return.
    fn drag_divider(&mut self, column: u16) {
        let wanted = column.saturating_sub(self.frame.body.x).saturating_add(1);
        let width = sidebar_width_for(wanted, self.frame.body.width);
        if self.divider.drag_to(width, self.frame.sidebar.width) {
            self.redraw = true;
        }
    }

    /// The button came up: the drag is over, and its width is kept.
    fn release_divider(&mut self) {
        if self.divider.release() {
            self.save_sidebar_width();
        } else {
            // Another forestui may have chosen one during the press.
            self.divider.width = self.settings.sidebar_width;
        }
        self.redraw = true;
    }

    /// Write the sidebar width to the settings file, if it changed. Once per
    /// drag or reset, never per motion report.
    fn save_sidebar_width(&mut self) {
        if self.settings.sidebar_width == self.divider.width {
            return;
        }
        let from = self.settings.clone();
        let to = crate::models::Settings {
            sidebar_width: self.divider.width,
            ..from.clone()
        };
        if let Err(error) = self.change_settings(&from, &to) {
            self.notify(
                format!("Could not save the sidebar width: {error}"),
                crate::app::Severity::Error,
            );
        }
    }

    /// Fold a repository row shut, or open it again.
    ///
    /// Folding is a view operation and leaves the selection alone — unless the
    /// selected worktree is the thing being hidden. Keeping it would leave the
    /// detail pane describing a row that is no longer on screen, with the
    /// sidebar cursor pointing at whatever slid into its place, so the selection
    /// falls back to the repository that swallowed it.
    pub fn toggle_collapsed(&mut self, index: usize) {
        let (id, workspace) = match self.rows.get(index) {
            Some(SidebarRow::Repository { id, .. }) => (*id, false),
            Some(SidebarRow::Workspace { id, .. }) => (*id, true),
            _ => return,
        };
        let collapsing = self.collapsed.insert(id);
        if !collapsing {
            self.collapsed.remove(&id);
        }

        if collapsing && workspace {
            // A repository or worktree inside the workspace being folded
            // away falls back to the workspace itself.
            let inside = self
                .state
                .selection
                .repository_id()
                .and_then(|repo| self.state.find_repository(repo))
                .and_then(|repo| self.state.workspace_of(repo))
                .is_some_and(|w| w.id == id);
            if inside {
                self.state.select_workspace(id);
                self.refresh_sidebar_and_detail();
                return;
            }
        }
        let hides_selection = collapsing
            && !workspace
            && self.state.selection.repository_id() == Some(id)
            && self.state.selection.worktree_id().is_some();
        if hides_selection {
            self.state.select_repository(id);
            self.refresh_sidebar_and_detail();
            return;
        }

        self.refresh_sidebar();
    }

    /// Route the wheel to the pane the pointer is over, not the focused one.
    ///
    /// The pointer is the thing the user is aiming with, so a pane the
    /// mouse is nowhere near must not move.
    fn scroll_at(&mut self, column: u16, row: u16, delta: isize) {
        if contains(self.frame.sidebar, column, row) {
            self.scroll_sidebar(delta);
        } else if contains(self.frame.detail, column, row) {
            self.scroll_detail(delta);
        }
    }

    /// Start a scrollbar drag, if the press landed on the bar.
    ///
    /// Pressing the thumb picks it up where it was grabbed. Pressing the bare
    /// track pages the thumb to the pointer first and then behaves as if it had
    /// been grabbed by its middle, so the press and any drag that follows are
    /// one continuous gesture rather than a jump and then a second one.
    ///
    /// Focus is left alone on purpose: scrolling something is not the same as
    /// aiming at it, and stealing focus here would move the keyboard cursor into
    /// the pane every time the user only wanted to read further down.
    fn grab_scrollbar(&mut self, column: u16, row: u16) -> bool {
        // A press that is not on the track ends any grab the last gesture left
        // behind. Releases can go missing — the pointer leaving the terminal
        // mid-drag is enough — and a stale offset would make the next drag
        // anywhere in the pane scroll it with no bar held.
        let Some(geom) = self.pane.scrollbar else {
            self.pane.scroll_drag = None;
            return false;
        };
        if !contains(geom.track, column, row) {
            self.pane.scroll_drag = None;
            return false;
        }

        let local = row - geom.track.y;
        let top = geom.thumb_top(self.pane.scroll);
        let grab = if local >= top && local < top.saturating_add(geom.thumb) {
            local - top
        } else {
            let middle = geom.thumb / 2;
            self.pane.scroll = geom.offset_at(local.saturating_sub(middle));
            middle.min(local)
        };

        self.pane.scroll_drag = Some(grab);
        true
    }

    /// Continue a scrollbar drag. Silent unless a drag is actually in progress,
    /// so a drag begun anywhere else cannot move the pane.
    fn drag_scrollbar(&mut self, row: u16) {
        let (Some(geom), Some(grab)) = (self.pane.scrollbar, self.pane.scroll_drag) else {
            return;
        };
        // Above the track this saturates to the top; below it, clamping to the
        // last row and letting `offset_at` cap the result pins it to the bottom.
        let local = row
            .saturating_sub(geom.track.y)
            .min(geom.track.height.saturating_sub(1));
        let next = geom.offset_at(local.saturating_sub(grab));
        if next != self.pane.scroll {
            self.pane.scroll = next;
            self.redraw = true;
        }
    }

    /// Scroll the detail pane's viewport. Deliberately independent of the focus
    /// ring: reading something is not the same as aiming at it.
    pub(super) fn scroll_detail(&mut self, delta: isize) {
        let next = (self.pane.scroll as isize + delta * SCROLL_STEP).max(0);
        // The upper bound depends on content height, which only the renderer
        // knows; it clamps there and writes the value back.
        self.pane.scroll = next as u16;
    }

    fn scroll_sidebar(&mut self, delta: isize) {
        self.move_sidebar(delta);
    }

    /// Apply a click to a modal control: always focus it, then do whatever that
    /// kind of control does when driven from the keyboard.
    fn click_modal_control(&mut self, index: usize, click: ModalClick) {
        use ratatui::crossterm::event::KeyCode;

        if let Some(modal) = self.modals.last_mut() {
            if !modal.set_focus(index) {
                return;
            }
            if let ModalClick::Row(row) = click {
                modal.set_row(row);
            }
        }
        match click {
            ModalClick::Activate => self.send_modal_key(KeyCode::Enter),
            ModalClick::Cycle(Direction::Next) => self.send_modal_key(KeyCode::Right),
            ModalClick::Cycle(Direction::Previous) => self.send_modal_key(KeyCode::Left),
            // Focusing a field must not submit the dialog, and selecting a row
            // is already done above.
            ModalClick::Focus | ModalClick::Row(_) => {}
        }
    }

    fn send_modal_key(&mut self, code: ratatui::crossterm::event::KeyCode) {
        use ratatui::crossterm::event::{KeyEvent, KeyEventKind, KeyEventState, KeyModifiers};
        self.handle_modal_key(KeyEvent {
            code,
            modifiers: KeyModifiers::NONE,
            kind: KeyEventKind::Press,
            state: KeyEventState::NONE,
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::app::detail::Action;
    use crate::app::detail::Field;
    use crate::app::test_support::{app_with_fixture, click, key, rect, snapshot_drawn, wheel};
    use crate::event::AppEvent;
    use crate::event::Severity;
    use crate::modal::Modal;
    use crate::services::git;
    use ratatui::crossterm::event::KeyCode;
    use std::path::PathBuf;

    #[tokio::test]
    async fn hit_at_prefers_the_last_recorded_region() {
        let (_dir, mut app) = app_with_fixture();
        app.push_hit(rect(0, 0, 10, 1), HitTarget::SidebarRow(3));
        // A modal drawn afterwards covers the same cell and must win.
        app.push_hit(
            rect(0, 0, 10, 1),
            HitTarget::ModalControl {
                index: 1,
                click: ModalClick::Activate,
            },
        );

        assert_eq!(
            app.hit_at(5, 0),
            Some(HitTarget::ModalControl {
                index: 1,
                click: ModalClick::Activate
            })
        );
        assert_eq!(app.hit_at(50, 0), None, "outside every region");
        assert_eq!(app.hit_at(5, 9), None, "wrong row");
    }

    /// The footer is a row of buttons, and a click on one says which binding
    /// was meant. Replaying it as a keystroke let a focused rename field eat it
    /// as text — every footer button was dead while renaming.
    #[tokio::test]
    async fn a_footer_click_works_while_a_rename_field_has_focus() {
        let (_dir, mut app) = app_with_fixture();
        app.handle_key(key(KeyCode::Down));
        app.sessions = Some(Vec::new());
        snapshot_drawn(&mut app);

        app.focus = Focus::Detail;
        app.pane.index = app
            .detail_items()
            .iter()
            .position(|item| *item == DetailItem::Field(Field::WorktreeName))
            .expect("rename field present");
        let name = app.rename.name.value().to_string();

        app.push_hit(rect(0, 40, 10, 1), HitTarget::FooterKey('s'));
        app.handle_mouse(click(2, 40));

        assert_eq!(app.modals.len(), 1, "the settings dialog never opened");
        assert_eq!(
            app.rename.name.value(),
            name,
            "the click was typed into the rename field"
        );
    }

    #[tokio::test]
    async fn a_toast_swallows_the_clicks_it_covers() {
        let (_dir, mut app) = app_with_fixture();
        // A control is recorded first, then a toast is drawn over the same cell.
        app.push_hit(rect(10, 5, 20, 3), HitTarget::DetailItem(0));
        app.push_hit(rect(10, 5, 20, 3), HitTarget::Notification);

        assert_eq!(
            app.hit_at(12, 6),
            Some(HitTarget::Notification),
            "the toast must win the cells it covers, or the control under it runs"
        );
    }

    #[tokio::test]
    async fn an_open_modal_owns_the_wheel_as_well_as_the_click() {
        let (_dir, mut app) = app_with_fixture();
        app.frame.sidebar = rect(0, 0, 30, 20);
        let before = app.state.selection;

        // The panes are still drawn behind a modal, so they are still
        // hit-testable; only the guard stops the wheel reaching them.
        app.handle_key(key(KeyCode::Char('s')));
        assert_eq!(app.modals.len(), 1);
        app.handle_mouse(wheel(4, 5));

        assert_eq!(
            app.state.selection, before,
            "the wheel reselected the sidebar behind an open modal"
        );
    }

    #[tokio::test]
    async fn clicking_a_sidebar_row_selects_it() {
        let (_dir, mut app) = app_with_fixture();
        assert!(app.state.selection.is_repository());

        app.push_hit(rect(0, 1, 30, 1), HitTarget::SidebarRow(1));
        app.handle_mouse(click(4, 1));

        assert_eq!(app.sidebar_index, 1);
        assert!(app.state.selection.is_worktree());
        assert_eq!(app.focus, Focus::Sidebar);
    }

    #[tokio::test]
    async fn clicking_a_detail_control_focuses_and_runs_it() {
        let (_dir, mut app) = app_with_fixture();
        app.sessions = Some(Vec::new());
        app.issues = Some(Vec::new());
        snapshot_drawn(&mut app);

        let index = app
            .detail_items()
            .iter()
            .position(|item| *item == DetailItem::Action(Action::Terminal))
            .expect("terminal control present");
        app.push_hit(rect(40, 5, 12, 1), HitTarget::DetailItem(index));
        app.handle_mouse(click(45, 5));

        assert_eq!(app.focus, Focus::Detail);
        assert_eq!(app.pane.index, index);
        // The fixture's directories do not exist, so the action refuses loudly
        // rather than silently opening a window somewhere else.
        assert_eq!(app.notifications.len(), 1);
        assert!(app.notifications[0].text.contains("no longer exists"));
    }

    /// A control the frame drew as disabled must not fire — from the mouse or
    /// from Enter. The greyed-out `↓ Git Pull (No remote)` used to run `git
    /// pull` anyway and answer with an error toast. A click must not take
    /// focus either: a focused control renders with the full accent style, so
    /// moving the cursor there made a disabled `[Del]` light up as if it ran.
    #[tokio::test]
    async fn a_disabled_control_does_not_activate() {
        let (_dir, mut app) = app_with_fixture();
        app.sessions = Some(Vec::new());
        app.issues = Some(Vec::new());
        // The fixture has no remote, so the sync control renders disabled.
        assert!(!app.meta.has_remote);
        snapshot_drawn(&mut app);

        let index = app
            .detail_items()
            .iter()
            .position(|item| *item == DetailItem::Action(Action::Sync))
            .expect("sync control present");
        assert!(!app.pane.drawn[index].1, "sync should be drawn disabled");

        app.push_hit(rect(40, 5, 12, 1), HitTarget::DetailItem(index));
        app.handle_mouse(click(45, 5));
        assert!(app.notifications.is_empty(), "the click ran the action");
        assert_eq!(app.focus, Focus::Sidebar, "the click focused the control");

        app.focus = Focus::Detail;
        app.pane.index = index;
        app.handle_key(key(KeyCode::Enter));
        assert!(app.notifications.is_empty(), "Enter ran the action");
    }

    /// A background event drained in the same batch as a click must not remap
    /// the clicked index onto a different control: activation resolves against
    /// the snapshot of the frame the user saw.
    #[tokio::test]
    async fn a_click_resolves_against_the_drawn_frame_not_the_live_list() {
        let (_dir, mut app) = app_with_fixture();
        app.sessions = Some(Vec::new());
        app.issues = Some(Vec::new());
        snapshot_drawn(&mut app);

        // On the drawn frame (zero issues), this index is Remove Repository.
        let index = app
            .detail_items()
            .iter()
            .position(|item| *item == DetailItem::Action(Action::RemoveRepository))
            .expect("remove control present");
        app.push_hit(rect(40, 5, 20, 1), HitTarget::DetailItem(index));

        // Issues finish loading before the click is handled; the live list
        // grows and `index` would now point at CreateFromIssue(0).
        let path = app
            .state
            .selected_repository()
            .expect("repository selected")
            .source_path
            .clone();
        app.handle_event(AppEvent::Issues {
            path,
            issues: vec![
                serde_json::from_str(
                    r#"{"number":1,"title":"t","createdAt":"2026-01-01T00:00:00Z",
                        "updatedAt":"2026-01-01T00:00:00Z","labels":[]}"#,
                )
                .expect("issue fixture"),
            ],
        });
        assert_eq!(
            app.detail_items().get(index),
            Some(&DetailItem::Action(Action::CreateFromIssue(0))),
            "precondition: the live list did remap the index"
        );

        app.handle_mouse(click(45, 5));
        // Remove Repository opens the confirm modal; CreateFromIssue would
        // instead have started a branch load with no modal.
        assert!(
            matches!(app.modals.last(), Some(Modal::Confirm(_))),
            "the click fired the remapped control instead of the drawn one"
        );
    }

    #[tokio::test]
    async fn clicking_a_detail_field_only_moves_focus() {
        let (_dir, mut app) = app_with_fixture();
        app.handle_key(key(KeyCode::Down));
        app.sessions = Some(Vec::new());
        snapshot_drawn(&mut app);

        let index = app
            .detail_items()
            .iter()
            .position(|item| *item == DetailItem::Field(Field::BranchName))
            .expect("rename field present");
        app.push_hit(rect(40, 9, 20, 1), HitTarget::DetailItem(index));
        app.handle_mouse(click(42, 9));

        assert_eq!(app.pane.index, index);
        assert!(app.notifications.is_empty(), "a field is not an action");
    }

    #[tokio::test]
    async fn a_modal_swallows_clicks_on_the_panes_behind_it() {
        let (_dir, mut app) = app_with_fixture();
        app.handle_key(key(KeyCode::Char('a')));
        assert_eq!(app.modals.len(), 1);

        let before = app.sidebar_index;
        app.push_hit(rect(0, 1, 30, 1), HitTarget::SidebarRow(1));
        app.handle_mouse(click(4, 1));

        assert_eq!(app.sidebar_index, before, "the modal keeps the click");
        assert_eq!(app.modals.len(), 1);
    }

    #[tokio::test]
    async fn clicking_confirm_delete_runs_the_deletion() {
        let (_dir, mut app) = app_with_fixture();
        app.handle_key(key(KeyCode::Down));
        let worktree_id = app
            .state
            .selection
            .worktree_id()
            .expect("worktree selected");
        app.handle_key(key(KeyCode::Char('d')));
        assert!(matches!(app.modals.last(), Some(Modal::Confirm(_))));

        // Index 1 is Delete; index 0 would be Cancel.
        app.push_hit(
            rect(10, 10, 10, 1),
            HitTarget::ModalControl {
                index: 1,
                click: ModalClick::Activate,
            },
        );
        app.handle_mouse(click(12, 10));

        assert!(app.modals.is_empty());
        // Removal is asynchronous now; the click only dispatches it. The entry
        // goes when the git result is folded.
        assert!(app.state.find_worktree(worktree_id).is_some());
        app.handle_event(AppEvent::WorktreeRemoveResult {
            worktree_id,
            outcome: Ok(git::RemoveOutcome::Removed),
        });
        assert!(app.state.find_worktree(worktree_id).is_none());
    }

    #[tokio::test]
    async fn clicking_a_field_or_cycle_does_not_submit_the_modal() {
        let (_dir, mut app) = app_with_fixture();
        app.handle_key(key(KeyCode::Char('s')));
        assert_eq!(app.modals.len(), 1);

        // The branch-prefix input. Clicking it must focus, not save.
        app.push_hit(
            rect(0, 0, 10, 3),
            HitTarget::ModalControl {
                index: crate::modal::SettingsModal::FOCUS_PREFIX,
                click: ModalClick::Focus,
            },
        );
        app.handle_mouse(click(2, 1));
        assert_eq!(app.modals.len(), 1, "clicking a field closed the dialog");

        // The editor cycle: clicking advances it, still without saving.
        let before = match app.modals.last() {
            Some(Modal::Settings(m)) => m.editor_index,
            _ => panic!("settings modal expected"),
        };
        app.push_hit(
            rect(0, 5, 20, 1),
            HitTarget::ModalControl {
                index: crate::modal::SettingsModal::FOCUS_EDITOR,
                click: ModalClick::Cycle(Direction::Next),
            },
        );
        app.handle_mouse(click(3, 5));
        assert_eq!(app.modals.len(), 1, "clicking a cycle closed the dialog");
        let advanced = match app.modals.last() {
            Some(Modal::Settings(m)) => {
                assert_ne!(m.editor_index, before, "cycle did not advance");
                m.editor_index
            }
            _ => panic!("settings modal expected"),
        };

        // `Previous` steps back to exactly where it started — not merely
        // "somewhere else", which a second forward step would also satisfy.
        app.push_hit(
            rect(0, 5, 20, 1),
            HitTarget::ModalControl {
                index: crate::modal::SettingsModal::FOCUS_EDITOR,
                click: ModalClick::Cycle(Direction::Previous),
            },
        );
        app.handle_mouse(click(3, 5));
        match app.modals.last() {
            Some(Modal::Settings(m)) => assert_eq!(
                m.editor_index, before,
                "stepping back from {advanced} landed on {} instead of {before}",
                m.editor_index
            ),
            _ => panic!("settings modal expected"),
        }
    }

    #[tokio::test]
    async fn clicking_a_branch_row_selects_that_row() {
        use crate::modal::AddWorktreeModal;
        let (_dir, mut app) = app_with_fixture();
        let repo = app.state.repositories()[0].clone();
        let branches = vec!["main".into(), "release-2".into(), "feat/other".into()];
        let mut modal = AddWorktreeModal::new(
            &repo,
            branches,
            vec![],
            PathBuf::from("/forest"),
            "feat/".into(),
        );
        modal.new_branch = false;
        app.modals.push(Modal::AddWorktree(Box::new(modal)));

        app.push_hit(
            rect(0, 7, 40, 1),
            HitTarget::ModalControl {
                index: 3,
                click: ModalClick::Row(2),
            },
        );
        app.handle_mouse(click(5, 7));

        match app.modals.last() {
            Some(Modal::AddWorktree(m)) => {
                assert_eq!(m.search_index, 2, "the clicked row was not selected");
                assert_eq!(m.focus, 3, "focus did not move to the results list");
            }
            _ => panic!("add-worktree modal expected"),
        }
    }

    #[tokio::test]
    async fn pointer_motion_is_ignored() {
        use ratatui::crossterm::event::{KeyModifiers, MouseButton, MouseEvent, MouseEventKind};
        let (_dir, mut app) = app_with_fixture();
        app.push_hit(rect(0, 1, 30, 1), HitTarget::SidebarRow(1));

        let at = |kind| MouseEvent {
            kind,
            column: 4,
            row: 1,
            modifiers: KeyModifiers::NONE,
        };
        // Motion and release must not act; only the press does.
        app.handle_mouse(at(MouseEventKind::Moved));
        app.handle_mouse(at(MouseEventKind::Drag(MouseButton::Left)));
        app.handle_mouse(at(MouseEventKind::Up(MouseButton::Left)));
        assert_eq!(app.sidebar_index, 0, "motion changed the selection");

        app.handle_mouse(at(MouseEventKind::Down(MouseButton::Left)));
        assert_eq!(app.sidebar_index, 1);
    }

    /// The wheel follows the pointer, not the keyboard focus. Scrolling the
    /// sidebar because the mouse happened to be over the detail pane was the
    /// reported bug.
    #[tokio::test]
    async fn scroll_wheel_follows_the_pointer_not_the_focus() {
        use ratatui::crossterm::event::{KeyModifiers, MouseEvent, MouseEventKind};
        let (_dir, mut app) = app_with_fixture();
        app.frame.sidebar = rect(0, 0, 35, 40);
        app.frame.detail = rect(35, 0, 115, 40);
        let wheel = |kind, column| MouseEvent {
            kind,
            column,
            row: 10,
            modifiers: KeyModifiers::NONE,
        };

        // Over the sidebar: the sidebar moves.
        app.handle_mouse(wheel(MouseEventKind::ScrollDown, 5));
        assert_eq!(app.sidebar_index, 1);
        app.handle_mouse(wheel(MouseEventKind::ScrollUp, 5));
        assert_eq!(app.sidebar_index, 0);

        // Over the detail pane, while the sidebar still has focus: the detail
        // pane scrolls and the selection is left alone.
        assert_eq!(app.focus, Focus::Sidebar);
        app.handle_mouse(wheel(MouseEventKind::ScrollDown, 90));
        assert_eq!(app.sidebar_index, 0, "the wheel moved the wrong pane");
        assert_eq!(app.pane.scroll, SCROLL_STEP as u16);

        // And it never scrolls above the top.
        app.handle_mouse(wheel(MouseEventKind::ScrollUp, 90));
        app.handle_mouse(wheel(MouseEventKind::ScrollUp, 90));
        assert_eq!(app.pane.scroll, 0);
    }

    /// Dragging the scrollbar thumb scrolls the pane, and picking the thumb up
    /// part-way down must not snap it to the pointer.
    #[tokio::test]
    async fn dragging_the_scrollbar_thumb_scrolls_the_pane() {
        use ratatui::crossterm::event::{KeyModifiers, MouseButton, MouseEvent, MouseEventKind};
        let (_dir, mut app) = app_with_fixture();
        // A 20-row track over 120 lines of content: thumb 3 rows, travel 17,
        // max offset 100.
        let geom = ScrollbarGeom::new(rect(148, 2, 2, 20), 120).expect("content overflows");
        assert_eq!((geom.thumb, geom.travel, geom.max_offset), (3, 17, 100));
        app.pane.scrollbar = Some(geom);
        app.pane.scroll = 0;

        let at = |kind, row| MouseEvent {
            kind,
            column: 148,
            row,
            modifiers: KeyModifiers::NONE,
        };

        // Grab the thumb one row below its top; the offset must not move yet.
        app.handle_mouse(at(MouseEventKind::Down(MouseButton::Left), 3));
        assert_eq!(app.pane.scroll_drag, Some(1));
        assert_eq!(app.pane.scroll, 0, "grabbing the thumb moved the pane");

        // Drag down ten rows: the thumb top follows the grab point, not the
        // pointer, so it lands at row 10 of the track.
        app.handle_mouse(at(MouseEventKind::Drag(MouseButton::Left), 13));
        assert_eq!(app.pane.scroll, geom.offset_at(10));

        // Past the bottom of the track it pins to the end rather than running on.
        app.handle_mouse(at(MouseEventKind::Drag(MouseButton::Left), 200));
        assert_eq!(app.pane.scroll, geom.max_offset);

        // Above the top it pins to the start.
        app.handle_mouse(at(MouseEventKind::Drag(MouseButton::Left), 0));
        assert_eq!(app.pane.scroll, 0);

        // The release applies its own position before ending the gesture, so a
        // flick that ends past the last drag report is not thrown away.
        app.handle_mouse(at(MouseEventKind::Up(MouseButton::Left), 9));
        assert_eq!(app.pane.scroll, geom.offset_at(9 - 2 - 1));
        assert_eq!(app.pane.scroll_drag, None);
        app.pane.scroll = 0;
        app.handle_mouse(at(MouseEventKind::Drag(MouseButton::Left), 18));
        assert_eq!(app.pane.scroll, 0, "the pane scrolled after the release");
    }

    /// Pressing the bare track pages to the pointer instead of doing nothing.
    #[tokio::test]
    async fn pressing_the_scrollbar_track_pages_to_the_pointer() {
        use ratatui::crossterm::event::{KeyModifiers, MouseButton, MouseEvent, MouseEventKind};
        let (_dir, mut app) = app_with_fixture();
        let geom = ScrollbarGeom::new(rect(148, 2, 2, 20), 120).expect("content overflows");
        app.pane.scrollbar = Some(geom);
        app.pane.scroll = 0;
        let focus_before = app.focus;

        // Row 14 of the track, well below the resting thumb.
        app.handle_mouse(MouseEvent {
            kind: MouseEventKind::Down(MouseButton::Left),
            column: 148,
            row: 16,
            modifiers: KeyModifiers::NONE,
        });

        assert_eq!(app.pane.scroll, geom.offset_at(14 - geom.thumb / 2));
        assert!(
            app.pane.scroll_drag.is_some(),
            "the press did not begin a drag"
        );
        assert_eq!(app.focus, focus_before, "the scrollbar stole focus");
    }

    /// A drag that began somewhere else must not move the pane.
    #[tokio::test]
    async fn a_drag_outside_the_scrollbar_does_not_scroll() {
        use ratatui::crossterm::event::{KeyModifiers, MouseButton, MouseEvent, MouseEventKind};
        let (_dir, mut app) = app_with_fixture();
        app.pane.scrollbar = Some(ScrollbarGeom::new(rect(148, 2, 2, 20), 120).expect("overflows"));
        app.pane.scroll = 7;

        app.handle_mouse(MouseEvent {
            kind: MouseEventKind::Drag(MouseButton::Left),
            column: 40,
            row: 10,
            modifiers: KeyModifiers::NONE,
        });

        assert_eq!(app.pane.scroll, 7);
    }

    /// The thumb the renderer draws and the offset a drag computes have to be
    /// inverses, or the bar drifts under the pointer over a long drag.
    #[tokio::test]
    async fn thumb_position_and_offset_round_trip() {
        let geom = ScrollbarGeom::new(rect(0, 0, 2, 20), 120).expect("content overflows");
        for top in 0..=geom.travel {
            let offset = geom.offset_at(top);
            assert_eq!(
                geom.thumb_top(offset),
                top,
                "thumb top {top} did not survive"
            );
        }
    }

    /// A layout that moves under a still pointer — Tab scrolling a page —
    /// takes the hover with it: it follows the cell, not the control that
    /// used to be there, and only a change asks for a frame.
    #[tokio::test]
    async fn hover_follows_the_layout_under_a_still_pointer() {
        use ratatui::crossterm::event::{KeyModifiers, MouseEvent, MouseEventKind};
        let (_dir, mut app) = app_with_fixture();
        app.push_hit(rect(0, 0, 10, 1), HitTarget::SidebarRow(0));
        app.handle_mouse(MouseEvent {
            kind: MouseEventKind::Moved,
            column: 2,
            row: 0,
            modifiers: KeyModifiers::NONE,
        });
        assert_eq!(app.frame.hovered, Some(HitTarget::SidebarRow(0)));

        // The next frame puts a different row under the pointer.
        app.clear_hits();
        app.push_hit(rect(0, 0, 10, 1), HitTarget::SidebarRow(1));
        app.redraw = false;
        app.refresh_hover();
        assert_eq!(app.frame.hovered, Some(HitTarget::SidebarRow(1)));
        assert!(app.redraw, "the new highlight needs a frame");

        app.redraw = false;
        app.refresh_hover();
        assert!(!app.redraw, "an unchanged hover must not repaint");
    }

    /// Hover is what makes a control look clickable; it also must not repaint
    /// the app for every pointer report, which is why motion is tracked at all.
    #[tokio::test]
    async fn hover_tracks_the_pointer_and_only_repaints_on_a_change() {
        use ratatui::crossterm::event::{KeyModifiers, MouseEvent, MouseEventKind};
        let (_dir, mut app) = app_with_fixture();
        app.push_hit(rect(0, 0, 10, 1), HitTarget::SidebarRow(0));
        let moved = |column, row| MouseEvent {
            kind: MouseEventKind::Moved,
            column,
            row,
            modifiers: KeyModifiers::NONE,
        };

        app.redraw = false;
        app.handle_mouse(moved(2, 0));
        assert_eq!(app.frame.hovered, Some(HitTarget::SidebarRow(0)));
        assert!(app.redraw, "entering a control has to repaint it");

        // Moving within the same control changes nothing on screen.
        app.redraw = false;
        app.handle_mouse(moved(4, 0));
        assert!(!app.redraw, "a no-op move repainted the app");

        app.redraw = false;
        app.handle_mouse(moved(50, 30));
        assert_eq!(app.frame.hovered, None);
        assert!(app.redraw, "leaving a control has to repaint it");
    }

    /// A no-op pointer move must not cancel a repaint another event in the same
    /// drain already earned.
    #[tokio::test]
    async fn a_no_op_move_does_not_swallow_another_events_repaint() {
        use ratatui::crossterm::event::{Event, KeyModifiers, MouseEvent, MouseEventKind};
        let (_dir, mut app) = app_with_fixture();
        app.redraw = false;

        app.handle_event(AppEvent::Notify("hi".into(), Severity::Information));
        app.handle_event(AppEvent::Term(Event::Mouse(MouseEvent {
            kind: MouseEventKind::Moved,
            column: 200,
            row: 200,
            modifiers: KeyModifiers::NONE,
        })));

        assert!(app.redraw, "the notify's repaint was swallowed by the move");
    }

    /// Clicking a footer entry is the same as pressing its key.
    #[tokio::test]
    async fn clicking_the_footer_runs_the_binding() {
        use ratatui::crossterm::event::{KeyModifiers, MouseButton, MouseEvent, MouseEventKind};
        let (_dir, mut app) = app_with_fixture();
        app.push_hit(rect(0, 39, 10, 1), HitTarget::FooterKey('a'));

        app.handle_mouse(MouseEvent {
            kind: MouseEventKind::Down(MouseButton::Left),
            column: 3,
            row: 39,
            modifiers: KeyModifiers::NONE,
        });

        assert!(
            matches!(app.modals.last(), Some(Modal::AddRepository(_))),
            "clicking `a` in the footer did not open Add Repository"
        );
    }
}
