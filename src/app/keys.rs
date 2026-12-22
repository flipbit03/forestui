//! Keyboard input: global hotkeys, focus movement, and the rename fields.

use super::{Action, App, DetailItem, Field, Focus, PAGE_STEP};
use crate::modal::{AddRepositoryModal, Modal, SettingsModal};
use crate::models::SelectionKind;
use crate::text_input::{TextInput, is_plain_press};

/// Every key binding, in the order the footer renders them: `q` comes
/// right after `a`, where a clipped footer still shows it. The footer is the complete key surface — there is no help
/// screen, so a binding missing from this table is undiscoverable by design
/// review, not by accident. `handle_key` below must handle every character
/// listed here.
pub const BINDINGS: [(char, &str); 13] = [
    ('a', "Add"),
    ('q', "Quit"),
    ('w', "Add Worktree"),
    ('e', "Editor"),
    ('t', "Terminal"),
    ('o', "Files"),
    ('n', "Claude"),
    ('y', "YOLO"),
    ('h', "Archive"),
    ('d', "Delete"),
    ('s', "Settings"),
    ('r', "Refresh"),
    ('A', "Archived"),
];

/// Whether a footer key does anything for this kind of selection (issue #74
/// D10). Keys that do not are hidden from the footer and ignored when typed,
/// so the footer never shows a key that does nothing. By kind only, never by
/// state: a worktree whose folder is gone still shows `e`.
pub fn binding_applies(key: char, kind: SelectionKind) -> bool {
    match key {
        'w' => matches!(
            kind,
            SelectionKind::Repository
                | SelectionKind::WorkspaceRepository
                | SelectionKind::Worktree
        ),
        // A repository inside a workspace has no removal of its own (issue
        // #74 R5): removing the workspace is what untracks it.
        'd' => !matches!(
            kind,
            SelectionKind::None | SelectionKind::WorkspaceRepository
        ),
        'e' | 't' | 'o' | 'n' | 'y' => kind != SelectionKind::None,
        'h' => kind == SelectionKind::Worktree,
        _ => true,
    }
}

/// The footer entries for this kind of selection, in [`BINDINGS`] order.
/// `d` reads "Remove" where it only stops tracking (a repository or a
/// workspace — the folder is never touched) and "Delete" where it deletes
/// files (a worktree); both are six columns, so the footer's width holds.
pub fn bindings_for(kind: SelectionKind) -> impl Iterator<Item = (char, &'static str)> {
    BINDINGS
        .iter()
        .filter(move |(key, _)| binding_applies(*key, kind))
        .map(move |&(key, label)| match (key, kind) {
            ('d', SelectionKind::Repository | SelectionKind::Workspace) => (key, "Remove"),
            _ => (key, label),
        })
}

impl App {
    // --------------------------------------------------------------------- keys

    pub(super) fn handle_key(&mut self, key: ratatui::crossterm::event::KeyEvent) {
        use ratatui::crossterm::event::{KeyCode, KeyModifiers};

        if key.modifiers.contains(KeyModifiers::CONTROL) && key.code == KeyCode::Char('c') {
            self.request_quit();
            return;
        }

        if !self.modals.is_empty() {
            self.handle_modal_key(key);
            return;
        }

        // A focused text field owns every printable key. Resolved against the
        // drawn snapshot rather than re-walking the pane content on every
        // keypress — the snapshot is also what Enter and the mouse act on.
        if self.focus == Focus::Detail
            && let Some((DetailItem::Field(field), _)) =
                self.pane.drawn.get(self.pane.index).cloned()
            && self.handle_field_key(field, key)
        {
            return;
        }

        match key.code {
            KeyCode::Tab => {
                self.focus = match self.focus {
                    Focus::Sidebar => Focus::Detail,
                    Focus::Detail => Focus::Sidebar,
                };
                // Entering the pane should show where the cursor landed.
                self.pane.follow_focus = true;
                return;
            }
            KeyCode::Up => {
                match self.focus {
                    Focus::Sidebar => self.move_sidebar(-1),
                    Focus::Detail => {
                        self.pane.index = self.pane.index.saturating_sub(1);
                        self.pane.follow_focus = true;
                    }
                }
                return;
            }
            KeyCode::Down => {
                match self.focus {
                    Focus::Sidebar => self.move_sidebar(1),
                    Focus::Detail => {
                        let len = self.pane.drawn.len();
                        if len > 0 {
                            self.pane.index = (self.pane.index + 1).min(len - 1);
                        }
                        self.pane.follow_focus = true;
                    }
                }
                return;
            }
            // Bound to the viewport rather than the focus ring: in the detail
            // pane they page without moving the cursor.
            KeyCode::PageUp => {
                match self.focus {
                    Focus::Sidebar => self.move_sidebar(-PAGE_STEP),
                    Focus::Detail => self.scroll_detail(-PAGE_STEP),
                }
                return;
            }
            KeyCode::PageDown => {
                match self.focus {
                    Focus::Sidebar => self.move_sidebar(PAGE_STEP),
                    Focus::Detail => self.scroll_detail(PAGE_STEP),
                }
                return;
            }
            KeyCode::Enter => {
                match self.focus {
                    Focus::Sidebar => self.select_current_row(),
                    Focus::Detail => {
                        // The drawn snapshot, for the same reason as the mouse
                        // path: act on what the user saw, and never fire a
                        // control the frame showed as disabled.
                        if let Some((DetailItem::Action(action), enabled)) =
                            self.pane.drawn.get(self.pane.index).cloned()
                            && enabled
                        {
                            self.run_action(action);
                        }
                    }
                }
                return;
            }
            _ => {}
        }

        // K/J reorder the *pinned* sessions while the cursor is on one of a
        // pinned card's controls. Contextual on purpose: the footer is full,
        // and outside a pinned card the keys mean nothing — recency orders the
        // rest and cannot be rearranged.
        if self.focus == Focus::Detail
            && let KeyCode::Char(step @ ('K' | 'J')) = key.code
            && is_plain_press(key)
            && self.move_focused_pin(if step == 'K' { -1 } else { 1 })
        {
            return;
        }

        if let KeyCode::Char(binding) = key.code
            && is_plain_press(key)
        {
            self.run_binding(binding);
        }
    }

    /// Run a footer binding by its character.
    ///
    /// Split out because clicking the footer is not the same as typing: the
    /// click already says which binding was meant, so it must not be re-routed
    /// into a focused rename field, where `d Delete` would have been typed into
    /// the name instead of deleting anything.
    pub(super) fn run_binding(&mut self, binding: char) {
        use ratatui::crossterm::event::KeyCode;

        // A key the footer does not show for this selection does nothing.
        if !binding_applies(binding, self.state.selection_kind()) {
            return;
        }

        match KeyCode::Char(binding) {
            KeyCode::Char('q') => self.request_quit(),
            KeyCode::Char('a') => {
                self.modals
                    .push(Modal::AddRepository(AddRepositoryModal::for_state(
                        &self.state,
                    )))
            }
            KeyCode::Char('w') => self.action_add_worktree(),
            KeyCode::Char('e') => self.run_action(Action::Editor),
            KeyCode::Char('t') => self.run_action(Action::Terminal),
            KeyCode::Char('o') => self.run_action(Action::Files),
            KeyCode::Char('n') => self.run_action(Action::ClaudeNew),
            KeyCode::Char('y') => self.run_action(Action::ClaudeYolo),
            KeyCode::Char('h') => self.action_toggle_archive(),
            KeyCode::Char('d') => self.action_delete(),
            KeyCode::Char('s') => self
                .modals
                .push(Modal::Settings(Box::new(SettingsModal::new(
                    &self.settings,
                )))),
            KeyCode::Char('r') => {
                // The cursor needs no moving: nothing in state changed yet,
                // so the rows come out as they were.
                self.rebuild_rows();
                self.reload_detail();
                // Refresh is the gesture for "I know something changed" — it
                // runs the whole reconcile: worktrees, workspaces, sessions,
                // and every folder watch re-registered.
                self.reconcile_all();
            }
            KeyCode::Char('A') => {
                self.state.show_archived = !self.state.show_archived;
                // The section is the list's last, so no other row moves. (A
                // cursor on a row it hides goes to the last one left, and the
                // pane stays on the hidden worktree.)
                self.rebuild_rows();
            }
            _ => {}
        }
    }

    /// Route a key to a focused rename field. Returns true when consumed.
    fn handle_field_key(&mut self, field: Field, key: ratatui::crossterm::event::KeyEvent) -> bool {
        use ratatui::crossterm::event::KeyCode;

        if matches!(
            key.code,
            KeyCode::Tab | KeyCode::BackTab | KeyCode::Up | KeyCode::Down
        ) {
            return false;
        }
        if key.code == KeyCode::Enter {
            self.submit_rename(field);
            return true;
        }

        // Escape has to hand focus back as well as undo the edit — a focused
        // field swallows every printable key, so the global hotkeys are
        // unreachable from here otherwise.
        if key.code == KeyCode::Esc {
            self.reset_rename_fields();
            self.focus = Focus::Sidebar;
            return true;
        }

        let input = match field {
            Field::WorktreeName => &mut self.rename.name,
            Field::BranchName => &mut self.rename.branch,
        };
        input.apply_edit_key(key)
    }

    fn reset_rename_fields(&mut self) {
        if let Some((_repo, worktree)) = self.state.selected_worktree() {
            self.rename.name = TextInput::new(worktree.name.clone());
            self.rename.branch = TextInput::new(worktree.branch.clone());
        }
    }
}

#[cfg(test)]
mod binding_tests {
    use super::{BINDINGS, bindings_for};
    use crate::models::SelectionKind;

    const KINDS: [SelectionKind; 4] = [
        SelectionKind::None,
        SelectionKind::Repository,
        SelectionKind::Worktree,
        SelectionKind::Workspace,
    ];

    /// The footer is the app's only key-discovery surface, so it has to fit
    /// the widths people actually run. One entry costs `" k "` (3) plus
    /// `"{label} "`; the final trailing space may fall off the edge. The sweep
    /// captures at 140 columns — an entry that does not fit there is invisible
    /// in every baseline and undiscoverable on most real terminals. Measured
    /// for the widest selection kind, whichever that is.
    #[test]
    fn the_footer_fits_a_140_column_terminal() {
        let widest = KINDS
            .iter()
            .map(|&kind| {
                bindings_for(kind)
                    .map(|(_, label)| 3 + label.chars().count() + 1)
                    .sum::<usize>()
            })
            .max()
            .unwrap_or(0);
        assert!(
            widest - 1 <= 140,
            "the footer needs {widest} columns; shorten a label"
        );
        // A worktree shows every key, so it is the widest.
        assert_eq!(
            bindings_for(SelectionKind::Worktree).count(),
            BINDINGS.len()
        );
    }

    /// The table in issue #74 D10.
    #[test]
    fn footer_keys_follow_the_selection_kind() {
        let keys = |kind| bindings_for(kind).map(|(k, _)| k).collect::<String>();
        assert_eq!(keys(SelectionKind::None), "aqsrA");
        assert_eq!(keys(SelectionKind::Repository), "aqwetonydsrA");
        assert_eq!(keys(SelectionKind::Worktree), "aqwetonyhdsrA");
        assert_eq!(keys(SelectionKind::Workspace), "aqetonydsrA");
        // A repository inside a workspace: a full repository, but with no
        // removal of its own (issue #74 R13.3).
        assert_eq!(keys(SelectionKind::WorkspaceRepository), "aqwetonysrA");
        // `d` names what it does: stop tracking, or delete files.
        let d = |kind| {
            bindings_for(kind)
                .find(|(k, _)| *k == 'd')
                .map(|(_, label)| label)
        };
        assert_eq!(d(SelectionKind::Workspace), Some("Remove"));
        assert_eq!(d(SelectionKind::Repository), Some("Remove"));
        assert_eq!(d(SelectionKind::Worktree), Some("Delete"));
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::app::test_support::{app_with_fixture, ctrl, key, snapshot_drawn};
    use ratatui::crossterm::event::KeyCode;

    #[tokio::test]
    async fn typing_in_a_rename_field_does_not_trigger_hotkeys() {
        let (_dir, mut app) = app_with_fixture();
        app.handle_key(key(KeyCode::Down));
        app.sessions = Some(Vec::new());
        snapshot_drawn(&mut app);

        app.focus = Focus::Detail;
        let index = app
            .detail_items()
            .iter()
            .position(|item| *item == DetailItem::Field(Field::WorktreeName))
            .expect("rename field present");
        app.pane.index = index;
        let original = app.rename.name.value().to_string();

        // 'q' would otherwise quit.
        app.handle_key(key(KeyCode::Char('q')));
        assert!(!app.should_quit);
        assert!(app.rename.name.value().ends_with('q'));

        // Escape undoes the edit and hands focus back, so hotkeys work again.
        app.handle_key(key(KeyCode::Esc));
        assert_eq!(app.rename.name.value(), original);
        assert_eq!(app.focus, Focus::Sidebar);
        app.handle_key(key(KeyCode::Char('q')));
        assert!(app.should_quit);
    }

    #[tokio::test]
    async fn quit_hotkey_quits_and_unknown_keys_do_nothing() {
        let (_dir, mut app) = app_with_fixture();
        // `?` is deliberately unbound: the footer is the complete key surface.
        app.handle_key(key(KeyCode::Char('?')));
        assert!(app.notifications.is_empty());
        assert!(app.modals.is_empty());

        app.handle_key(key(KeyCode::Char('q')));
        assert!(app.should_quit);
    }

    /// Defect B of issue #51: every binding fired on `Ctrl`+letter, so a
    /// `Ctrl+A` that reached the pane — which is exactly what tmux's own
    /// `bind C-a send-prefix` does — opened Add Repository, and `Ctrl+D`
    /// started deleting a worktree. `Ctrl+C` stays quit.
    #[tokio::test]
    async fn control_modified_keys_never_fire_footer_bindings() {
        let (_dir, mut app) = app_with_fixture();
        let archived_before = app.state.show_archived;

        for binding in ['a', 's', 'w', 'A', 'q'] {
            app.handle_key(ctrl(KeyCode::Char(binding)));
        }

        assert!(app.modals.is_empty(), "a Ctrl combination opened a modal");
        assert!(!app.should_quit, "Ctrl+Q quit the app");
        assert_eq!(
            app.state.show_archived, archived_before,
            "Ctrl+A toggled the archived section"
        );

        app.handle_key(ctrl(KeyCode::Char('c')));
        assert!(app.should_quit, "Ctrl+C no longer quits");
    }

    #[tokio::test]
    async fn opening_a_modal_captures_keys() {
        let (_dir, mut app) = app_with_fixture();
        app.handle_key(key(KeyCode::Char('a')));
        assert_eq!(app.modals.len(), 1);

        // 'q' now types into the modal instead of quitting.
        app.handle_key(key(KeyCode::Char('q')));
        assert!(!app.should_quit);

        app.handle_key(key(KeyCode::Esc));
        assert!(app.modals.is_empty());
    }
}
