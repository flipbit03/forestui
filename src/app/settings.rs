//! The settings this run works with, kept in step with the file that every
//! running forestui shares.

use super::{App, detail};
use crate::models::Settings;

impl App {
    /// Make one change to the settings: what differs between `from` and `to`.
    /// It goes on top of whatever the file says by now, so a change another
    /// forestui made meanwhile is kept. It applies here even if saving fails.
    pub(super) fn change_settings(
        &mut self,
        from: &Settings,
        to: &Settings,
    ) -> std::io::Result<()> {
        let current = match &mut self.settings_file {
            Some(file) => file.catch_up(&self.settings),
            None => self.settings.clone(),
        };
        let changed = current.with_change(from, to);
        let saved = match &mut self.settings_file {
            Some(file) => file.save(&changed),
            None => Ok(()),
        };
        self.apply_settings(changed);
        saved
    }

    /// The settings file may have changed: take what another forestui, or an
    /// editor, saved in it. Our own save comes by here too and changes nothing.
    pub(super) fn reread_settings(&mut self) {
        if let Some(file) = &mut self.settings_file {
            let now = file.catch_up(&self.settings);
            if now != self.settings {
                self.apply_settings(now);
                self.redraw = true;
            }
        }
    }

    fn apply_settings(&mut self, settings: Settings) {
        let focused = self.pane.drawn.get(self.pane.index).cloned();
        self.settings = settings;
        // The theme is up to the dialogs while one of them previews another.
        let theme = crate::modal::settings_changed(&mut self.modals, &self.settings);
        if let Some(theme) = theme {
            crate::theme::set_active(theme);
        }
        if !self.divider.dragging {
            self.divider.width = self.settings.sidebar_width;
        }
        // What a row says of its branch depends on the prefix.
        self.refresh_sidebar();
        // Buttons may have come or gone above the control the cursor is on.
        let items = detail::drawn(&detail::content(self));
        if items != self.pane.drawn
            && let Some((focused, _)) = focused
            && let Some(index) = items.iter().position(|(item, _)| *item == focused)
        {
            self.pane.index = index;
            // The next key may come before the next frame, and the index is only
            // right for the new controls. A click was aimed at the old ones.
            self.pane.drawn = items;
            self.frame.hits.clear();
        }
        // The tabs' look, the spinner and the title; only what differs is sent.
        self.agents_sync();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::app::test_support::{app_with_fixture, key};
    use crate::app::{Action, DetailItem};
    use crate::event::AppEvent;
    use crate::modal::{Modal, ModalResult, SettingsModal};
    use crate::models::CustomClaudeButton;
    use crate::services::settings::load_from;
    use ratatui::crossterm::event::KeyCode;
    use ratatui::{Terminal, backend::TestBackend};
    use std::path::Path;

    /// A forestui on a forest of its own, sharing the settings file at `path`.
    fn running(path: &Path) -> (tempfile::TempDir, App) {
        let (dir, mut app) = app_with_fixture();
        let (file, settings, _) = load_from(path.to_path_buf());
        app.settings_file = Some(file);
        app.apply_settings(settings);
        (dir, app)
    }

    fn set(app: &mut App, change: impl Fn(&mut Settings)) -> std::io::Result<()> {
        let from = app.settings.clone();
        let mut to = from.clone();
        change(&mut to);
        app.change_settings(&from, &to)
    }

    /// The watcher's report of a change to the settings file.
    fn told(app: &mut App, path: &Path) {
        let real = std::fs::canonicalize(path.parent().unwrap()).unwrap();
        app.redraw = false;
        app.handle_event(AppEvent::Fs(vec![real.join(path.file_name().unwrap())]));
    }

    fn dialog(app: &mut App) -> &mut SettingsModal {
        match app.modals.first_mut() {
            Some(Modal::Settings(dialog)) => dialog,
            other => panic!("no settings dialog: {other:?}"),
        }
    }

    fn button(name: &str) -> CustomClaudeButton {
        CustomClaudeButton {
            label: name.into(),
            prefix: name.into(),
            command: "claude".into(),
        }
    }

    #[tokio::test]
    async fn a_save_applies_in_every_running_forestui() {
        let _guard = crate::theme::test_lock();
        let home = tempfile::tempdir().unwrap();
        let path = home.path().join("settings.json");
        let ((_a, mut here), (_b, mut there)) = (running(&path), running(&path));
        set(&mut here, |s| {
            s.theme_name = "nord".into();
            s.sidebar_width = 50;
            s.tab_separator = "›".into();
        })
        .unwrap();
        crate::theme::set_active("forest-dark");
        told(&mut there, &path);
        assert_eq!(there.settings, here.settings);
        assert_eq!(there.divider.width, 50);
        assert_eq!(crate::theme::active().slug, "nord");
        assert!(there.redraw);
        // Our own save comes back as an event as well, and is no news.
        let text = std::fs::read_to_string(&path).unwrap();
        told(&mut here, &path);
        assert!(!here.redraw);
        assert_eq!(std::fs::read_to_string(&path).unwrap(), text);
    }

    /// Neither has heard of the other's save when it makes its own.
    #[tokio::test]
    async fn saves_close_together_keep_both_changes() {
        let _guard = crate::theme::test_lock();
        let home = tempfile::tempdir().unwrap();
        let path = home.path().join("settings.json");
        let ((_a, mut here), (_b, mut there)) = (running(&path), running(&path));
        set(&mut here, |s| {
            s.sidebar_width = 50;
            s.branch_prefix = "a/".into();
        })
        .unwrap();
        set(&mut there, |s| {
            s.default_editor = "nano".into();
            s.branch_prefix = "b/".into();
        })
        .unwrap();
        let says = |settings: &Settings| {
            (
                settings.sidebar_width,
                settings.default_editor.clone(),
                settings.branch_prefix.clone(),
            )
        };
        let both = (50, "nano".to_string(), "b/".to_string());
        assert_eq!(says(&there.settings), both, "the last one wins");
        assert_eq!(says(&load_from(path.clone()).1), both);
        told(&mut here, &path);
        assert_eq!(says(&here.settings), both);
    }

    #[tokio::test]
    async fn a_file_that_cannot_be_used_changes_nothing() {
        let _guard = crate::theme::test_lock();
        let home = tempfile::tempdir().unwrap();
        let path = home.path().join("settings.json");
        let (_dir, mut app) = running(&path);
        set(&mut app, |s| s.sidebar_width = 50).unwrap();
        let before = app.settings.clone();
        for bad in [
            "{\"sidebar_width\": 6",
            "",
            "[]",
            "{\"sidebar_width\": \"x\"}",
        ] {
            std::fs::write(&path, bad).unwrap();
            told(&mut app, &path);
            assert_eq!(app.settings, before, "{bad:?}");
            assert!(!app.redraw && app.notifications.is_empty());
        }
        std::fs::remove_file(&path).unwrap();
        told(&mut app, &path);
        assert_eq!(app.settings, before, "gone");
        // Repaired, it counts again.
        std::fs::write(&path, r#"{"config_version": 1, "sidebar_width": 60}"#).unwrap();
        told(&mut app, &path);
        assert_eq!(app.settings.sidebar_width, 60);
    }

    /// What could not be saved holds for this run, whatever others save.
    #[tokio::test]
    async fn an_unsaved_change_outlives_the_next_reread() {
        let _guard = crate::theme::test_lock();
        let home = tempfile::tempdir().unwrap();
        let path = home.path().join("settings.json");
        std::os::unix::fs::symlink("dotfiles/settings.json", &path).unwrap();
        let (_dir, mut app) = running(&path);
        let error = set(&mut app, |s| s.branch_prefix = "me/".into()).unwrap_err();
        assert!(error.to_string().contains("dotfiles"));
        assert_eq!(app.settings.branch_prefix, "me/");
        let real = home.path().join("dotfiles/settings.json");
        std::fs::create_dir(real.parent().unwrap()).unwrap();
        std::fs::write(&real, r#"{"config_version": 1, "sidebar_width": 60}"#).unwrap();
        told(&mut app, &real);
        assert_eq!(app.settings.branch_prefix, "me/");
        assert_eq!(app.settings.sidebar_width, 60);
    }

    #[tokio::test]
    async fn an_open_dialog_keeps_its_edits_and_follows_the_rest() {
        let _guard = crate::theme::test_lock();
        crate::theme::set_active("forest-dark");
        let home = tempfile::tempdir().unwrap();
        let path = home.path().join("settings.json");
        let ((_a, mut here), (_b, mut there)) = (running(&path), running(&path));
        here.handle_key(key(KeyCode::Char('s')));
        let open = dialog(&mut here);
        open.focus_control(SettingsModal::FOCUS_PREFIX);
        here.handle_key(key(KeyCode::Char('x')));
        assert_eq!(dialog(&mut here).branch_prefix.value(), "feat/x");

        set(&mut there, |s| {
            s.theme_name = "nord".into();
            s.branch_prefix = "theirs/".into();
            s.default_editor = "zed --wait".into();
            s.sidebar_width = 50;
        })
        .unwrap();
        crate::theme::set_active("forest-dark");
        told(&mut here, &path);
        let open = dialog(&mut here);
        assert_eq!(open.branch_prefix.value(), "feat/x", "being edited");
        assert_eq!(open.focus, SettingsModal::FOCUS_PREFIX);
        assert_eq!(open.theme_slug, "nord");
        assert_eq!(open.editor_label(), "zed --wait (custom)");
        assert_eq!(crate::theme::active().slug, "nord");

        // Cancel: nothing old comes back.
        here.handle_key(key(KeyCode::Esc));
        assert!(here.modals.is_empty());
        assert_eq!(crate::theme::active().slug, "nord");
        assert_eq!(here.settings, there.settings);
        assert_eq!(load_from(path.clone()).1, there.settings);

        // Save: only the edit is new.
        here.handle_key(key(KeyCode::Char('s')));
        set(&mut there, |s| s.sidebar_width = 60).unwrap();
        dialog(&mut here).remote_control = false;
        dialog(&mut here).focus_control(SettingsModal::FOCUS_SAVE);
        here.handle_key(key(KeyCode::Enter));
        let saved = load_from(path).1;
        assert!(!saved.remote_control);
        assert_eq!(saved.sidebar_width, 60, "never heard of, and still kept");
        assert_eq!(saved.branch_prefix, "theirs/");
    }

    /// The dialogs opened from Settings hold copies of their own.
    #[tokio::test]
    async fn the_dialogs_on_top_follow_too() {
        let _guard = crate::theme::test_lock();
        crate::theme::set_active("forest-dark");
        let home = tempfile::tempdir().unwrap();
        let path = home.path().join("settings.json");
        let ((_a, mut here), (_b, mut there)) = (running(&path), running(&path));
        here.handle_key(key(KeyCode::Char('s')));
        here.modals
            .push(Modal::ThemePicker(crate::modal::ThemePickerModal::new()));
        here.handle_key(key(KeyCode::Down));
        let preview = crate::theme::active().slug;
        assert_ne!(preview, "forest-dark");
        set(&mut there, |s| {
            s.theme_name = "nord".into();
            s.custom_buttons = vec![button("one")];
        })
        .unwrap();
        crate::theme::set_active(preview);
        told(&mut here, &path);
        assert_eq!(crate::theme::active().slug, preview, "the preview stays");
        here.handle_key(key(KeyCode::Esc));
        assert_eq!(
            crate::theme::active().slug,
            "nord",
            "and ends at the new one"
        );

        let list = dialog(&mut here).custom_buttons.clone();
        here.modals
            .push(Modal::CustomButtons(crate::modal::CustomButtonsModal::new(
                list,
            )));
        set(&mut there, |s| s.custom_buttons.push(button("two"))).unwrap();
        told(&mut here, &path);
        here.handle_key(key(KeyCode::Char('s')));
        assert_eq!(dialog(&mut here).custom_buttons.len(), 2);
    }

    #[tokio::test]
    async fn the_pane_cursor_stays_on_its_control() {
        let _guard = crate::theme::test_lock();
        let home = tempfile::tempdir().unwrap();
        let path = home.path().join("settings.json");
        let ((_a, mut here), (_b, mut there)) = (running(&path), running(&path));
        here.sessions = Some(Vec::new());
        here.issues = Some(Vec::new());
        let mut terminal = Terminal::new(TestBackend::new(120, 60)).unwrap();
        terminal
            .draw(|f| crate::ui::draw(f, &mut here))
            .expect("draw");
        let remove = DetailItem::Action(Action::RemoveRepository);
        let at = |app: &App| app.detail_items().iter().position(|item| *item == remove);
        here.pane.index = at(&here).unwrap();
        let before = here.pane.index;
        set(&mut there, |s| s.custom_buttons = vec![button("one")]).unwrap();
        told(&mut here, &path);
        assert_eq!(Some(here.pane.index), at(&here));
        assert_eq!(here.pane.index, before + 1);
        // A key pressed before the next frame acts on that same control.
        assert_eq!(here.pane.drawn[here.pane.index].0, remove);
    }

    /// A press on the divider that moves nothing leaves the width another
    /// forestui chose meanwhile.
    #[tokio::test]
    async fn a_press_on_the_divider_keeps_the_new_width() {
        let _guard = crate::theme::test_lock();
        let home = tempfile::tempdir().unwrap();
        let path = home.path().join("settings.json");
        let ((_a, mut here), (_b, mut there)) = (running(&path), running(&path));
        let mut terminal = Terminal::new(TestBackend::new(120, 40)).unwrap();
        terminal
            .draw(|f| crate::ui::draw(f, &mut here))
            .expect("draw");
        let column = here.frame.sidebar.width - 1;
        let mouse = |kind| {
            AppEvent::Term(ratatui::crossterm::event::Event::Mouse(
                ratatui::crossterm::event::MouseEvent {
                    kind,
                    column,
                    row: 20,
                    modifiers: ratatui::crossterm::event::KeyModifiers::NONE,
                },
            ))
        };
        use ratatui::crossterm::event::{MouseButton, MouseEventKind};
        here.handle_event(mouse(MouseEventKind::Down(MouseButton::Left)));
        assert!(here.divider.dragging);
        set(&mut there, |s| s.sidebar_width = 55).unwrap();
        told(&mut here, &path);
        here.handle_event(mouse(MouseEventKind::Up(MouseButton::Left)));
        assert_eq!(here.divider.width, 55);
    }

    /// Looking at a button and leaving it alone must not cost the ones another
    /// forestui adds.
    #[tokio::test]
    async fn a_button_looked_at_does_not_freeze_the_list() {
        let _guard = crate::theme::test_lock();
        let home = tempfile::tempdir().unwrap();
        let path = home.path().join("settings.json");
        let ((_a, mut here), (_b, mut there)) = (running(&path), running(&path));
        set(&mut there, |s| s.custom_buttons = vec![button("one")]).unwrap();
        told(&mut here, &path);
        here.handle_key(key(KeyCode::Char('s')));
        let list = dialog(&mut here).custom_buttons.clone();
        here.modals
            .push(Modal::CustomButtons(crate::modal::CustomButtonsModal::new(
                list,
            )));
        here.handle_key(key(KeyCode::Char('e')));
        set(&mut there, |s| s.custom_buttons.insert(0, button("two"))).unwrap();
        told(&mut here, &path);
        here.handle_key(key(KeyCode::Esc));
        set(&mut there, |s| s.custom_buttons.push(button("three"))).unwrap();
        told(&mut here, &path);
        here.handle_key(key(KeyCode::Char('s')));
        let labels: Vec<_> = dialog(&mut here)
            .custom_buttons
            .iter()
            .map(|b| b.label.clone())
            .collect();
        assert_eq!(labels, ["two", "one", "three"]);
    }

    #[tokio::test]
    async fn a_divider_being_dragged_is_not_moved() {
        let _guard = crate::theme::test_lock();
        let home = tempfile::tempdir().unwrap();
        let path = home.path().join("settings.json");
        let ((_a, mut here), (_b, mut there)) = (running(&path), running(&path));
        here.divider.dragging = true;
        here.divider.width = 42;
        set(&mut there, |s| s.sidebar_width = 60).unwrap();
        told(&mut here, &path);
        assert_eq!(here.divider.width, 42);
    }

    /// Only what the user changed counts as a change: a value this build does
    /// not know is shown as its default, and saving leaves it as it is.
    #[test]
    fn saving_the_dialog_leaves_what_it_cannot_show() {
        let settings = Settings {
            theme_name: "from-a-newer-one".into(),
            sidebar_width: 50,
            ..Settings::default()
        };
        let mut dialog = Modal::Settings(Box::new(SettingsModal::new(&settings)));
        dialog.set_focus(SettingsModal::FOCUS_SAVE);
        let outcome = dialog.handle_key(key(KeyCode::Enter));
        let crate::modal::ModalOutcome::Submit(ModalResult::SettingsSaved { from, to }) = outcome
        else {
            panic!("not saved: {outcome:?}");
        };
        assert_eq!(settings.with_change(&from, &to), settings);
    }
}
