//! The Settings dialog: four pages behind one Save.

use super::{cycle_focus, edit_input, is_escape, wrap_dec};
use crate::modal::{
    AgentPickerModal, ClaudeIntegrationModal, CustomButtonsModal, Modal, ModalOutcome, ModalResult,
    TabPickerKind, TabPickerModal, ThemePickerModal,
};
use crate::models::{CustomClaudeButton, Settings};
use crate::text_input::TextInput;
use ratatui::crossterm::event::{KeyCode, KeyEvent, KeyModifiers};

const EDITORS: [(&str, &str); 10] = [
    ("VS Code", "code"),
    ("Cursor", "cursor"),
    ("Neovim (tmux)", "nvim"),
    ("Vim (tmux)", "vim"),
    ("Helix (tmux)", "hx"),
    ("Emacs TUI (tmux)", "emacs -nw"),
    ("PyCharm", "pycharm"),
    ("Sublime Text", "subl"),
    ("Nano (tmux)", "nano"),
    ("Micro (tmux)", "micro"),
];

/// The Settings dialog's pages, left to right. Each holds settings that
/// belong together; nothing shares a row with an unrelated neighbour.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum SettingsTab {
    #[default]
    General,
    Appearance,
    Claude,
    Terminal,
}

impl SettingsTab {
    pub const ALL: [SettingsTab; 4] = [
        SettingsTab::General,
        SettingsTab::Appearance,
        SettingsTab::Claude,
        SettingsTab::Terminal,
    ];

    pub fn label(self) -> &'static str {
        match self {
            Self::General => "General",
            Self::Appearance => "Appearance",
            Self::Claude => "Claude",
            Self::Terminal => "Terminal",
        }
    }

    pub fn index(self) -> usize {
        Self::ALL.iter().position(|t| *t == self).unwrap_or(0)
    }

    pub fn from_index(index: usize) -> Self {
        Self::ALL[index % Self::ALL.len()]
    }

    fn step(self, forward: bool) -> Self {
        let len = Self::ALL.len();
        let index = self.index();
        Self::from_index(if forward { index + 1 } else { index + len - 1 })
    }

    /// This page's controls, in the order `ui/modals/settings.rs` draws them.
    pub fn controls(self) -> &'static [usize] {
        match self {
            Self::General => &[SettingsModal::FOCUS_EDITOR, SettingsModal::FOCUS_PREFIX],
            Self::Appearance => &[
                SettingsModal::FOCUS_THEME,
                SettingsModal::FOCUS_SPINNER,
                SettingsModal::FOCUS_SPEED,
                SettingsModal::FOCUS_TAB_DIM,
                SettingsModal::FOCUS_TAB_POSITION,
                SettingsModal::FOCUS_TAB_SEPARATOR,
                SettingsModal::FOCUS_TAB_COLOUR,
            ],
            Self::Claude => &[
                SettingsModal::FOCUS_INTEGRATION,
                SettingsModal::FOCUS_REMOTE_CONTROL,
                SettingsModal::FOCUS_MANAGE,
            ],
            Self::Terminal => &[SettingsModal::FOCUS_HOSTNAME, SettingsModal::FOCUS_PROGRESS],
        }
    }
}

/// The theme some settings name; the default for a name nobody knows.
pub(super) fn theme_slug(settings: &Settings) -> &'static str {
    crate::theme::by_slug(&settings.theme_name)
        .unwrap_or(&crate::theme::THEMES[0])
        .slug
}

#[derive(Debug)]
pub struct SettingsModal {
    /// What the dialog opened on, as it would save it: the difference to what
    /// it would save now is what the user changed.
    base: Settings,
    /// An index into [`EDITORS`], and past its end [`Self::custom_editor`].
    pub editor_index: usize,
    /// The editor from the settings file when it is not one of ours: one more
    /// choice, for as long as the dialog is open.
    custom_editor: Option<String>,
    /// Slug of the theme this dialog will save. The *active* theme may run
    /// ahead of it while the picker previews; Save persists this, Cancel
    /// restores the theme the dialog opened with.
    pub theme_slug: &'static str,
    /// What was active when the dialog opened, for the Cancel path.
    opened_with_theme: &'static str,
    pub branch_prefix: TextInput,
    pub custom_buttons: Vec<CustomClaudeButton>,
    /// Start Claude sessions with `--remote-control`.
    pub remote_control: bool,
    /// Spinner style slug, from `agent_status::SPINNERS`.
    pub agent_spinner: &'static str,
    /// Spinner frame duration, from `agent_status::SPEEDS_MS`.
    pub agent_spinner_ms: u64,
    /// OSC 9;4 progress in the outer terminal's tab: `None` is auto.
    pub agent_terminal_progress: Option<bool>,
    /// The machine's short name in the outer terminal title.
    pub title_hostname: bool,
    /// The tab look. Nothing reaches tmux until Save: the preview on the
    /// Appearance page is drawn by forestui itself, so Cancel has nothing
    /// to undo.
    pub tab_tag_dim: bool,
    pub tab_icon_position: crate::tab_look::IconPosition,
    /// Always a valid separator and colour: the settings file's values are
    /// checked on load, and the pickers only return valid ones.
    pub tab_separator: String,
    pub tab_separator_colour: String,
    /// Whether the user uninstalled the integration, for the Claude page's
    /// "automatic install" line. Display only: the opt-out lives in its own
    /// file (`claude_plugin::opted_out`), never in what Save writes.
    pub claude_plugin_opted_out: bool,
    /// The short hostname, read once when the dialog opens, for the help
    /// text that previews the title — never from the draw path.
    pub hostname: Option<String>,
    /// Snapshot, not a live read. The renderer runs on every frame, and asking
    /// on each one meant three file reads and three digests per repaint — I/O
    /// in a draw path, which stutters visibly on a slow or networked home.
    /// Refreshed when this dialog opens and whenever the integration dialog it
    /// opens is dismissed.
    pub integration_status: crate::services::claude_plugin::Status,
    /// The page on show. Switching keeps every unsaved edit: one Save covers
    /// all of them.
    pub tab: SettingsTab,
    /// The first section drawn when the page is taller than the terminal
    /// allows. Only the renderer knows what fits, so it owns this: it moves
    /// the window just enough to show the focused section, and leaves it
    /// alone otherwise.
    pub scroll: std::cell::Cell<usize>,
    /// Rows the renderer last had for the page. Below
    /// [`SettingsModal::MIN_PAGE_ROWS`] no section fits, so the page's
    /// controls leave the focus ring rather than take keys while unseen.
    /// Unknown until the first frame, and then reachable.
    pub page_rows: std::cell::Cell<u16>,
    /// One of the `FOCUS_*` constants; see [`SettingsModal`]. Always one the
    /// current page's [`SettingsModal::ring`] holds.
    pub focus: usize,
}

impl SettingsModal {
    /// Every control of every page. The renderer records clicks against the
    /// same constants `handle_key` matches on; [`SettingsTab::controls`] says
    /// which of them a page shows.
    pub const FOCUS_TABS: usize = 0;
    pub const FOCUS_EDITOR: usize = 1;
    pub const FOCUS_PREFIX: usize = 2;
    pub const FOCUS_THEME: usize = 3;
    pub const FOCUS_SPINNER: usize = 4;
    pub const FOCUS_SPEED: usize = 5;
    pub const FOCUS_INTEGRATION: usize = 6;
    pub const FOCUS_REMOTE_CONTROL: usize = 7;
    pub const FOCUS_MANAGE: usize = 8;
    pub const FOCUS_HOSTNAME: usize = 9;
    pub const FOCUS_PROGRESS: usize = 10;
    pub const FOCUS_TAB_DIM: usize = 11;
    pub const FOCUS_TAB_POSITION: usize = 12;
    pub const FOCUS_TAB_SEPARATOR: usize = 13;
    pub const FOCUS_TAB_COLOUR: usize = 14;
    pub const FOCUS_SAVE: usize = 15;
    pub const FOCUS_CANCEL: usize = 16;

    pub fn new(settings: &Settings) -> Self {
        // Resolve an unknown slug to the default once, here, so the dialog
        // and the picker only ever see valid themes.
        let theme_slug = theme_slug(settings);
        let editor = &settings.default_editor;
        let known = EDITORS.iter().position(|(_, command)| command == editor);
        let custom_editor =
            (known.is_none() && !editor.trim().is_empty()).then(|| editor.to_string());
        let look = crate::services::tmux_status::TabLook::from_settings(settings);
        let mut modal = Self {
            base: settings.clone(),
            editor_index: match &custom_editor {
                Some(_) => EDITORS.len(),
                None => known.unwrap_or(0),
            },
            custom_editor,
            opened_with_theme: theme_slug,
            theme_slug,
            branch_prefix: TextInput::new(settings.branch_prefix.clone()).with_placeholder("feat/"),
            custom_buttons: settings.custom_buttons.clone(),
            remote_control: settings.remote_control,
            agent_spinner: crate::agent_status::spinner(&settings.agent_spinner).slug,
            agent_spinner_ms: crate::agent_status::speed(settings.agent_spinner_ms),
            agent_terminal_progress: settings.agent_terminal_progress,
            title_hostname: settings.title_hostname,
            tab_tag_dim: look.dim,
            tab_icon_position: look.position,
            tab_separator: look.separator,
            tab_separator_colour: look.colour,
            // Unit tests render this page; they must not depend on the
            // developer's own opt-out.
            claude_plugin_opted_out: !cfg!(test) && crate::services::claude_plugin::opted_out(),
            hostname: crate::util::short_hostname(),
            integration_status: crate::services::claude_plugin::status(),
            tab: SettingsTab::General,
            scroll: std::cell::Cell::new(0),
            page_rows: std::cell::Cell::new(u16::MAX),
            // On the tab bar, where Left/Right already switch pages — the
            // first thing the dialog teaches is that it has more than one.
            focus: Self::FOCUS_TABS,
        };
        modal.base = modal.to_settings();
        modal
    }

    /// The saved settings changed under the dialog: what the user edited here
    /// stays as it is, and everything else shows what is saved now.
    pub fn settings_changed(&mut self, now: &Settings) {
        let edited = self.to_settings();
        let fresh = Self::new(now);
        let merged = fresh.base.with_change(&self.base, &edited);
        let mut next = Self::new(&merged);
        next.base = fresh.base;
        next.opened_with_theme = fresh.theme_slug;
        next.custom_editor = next
            .custom_editor
            .or(fresh.custom_editor)
            .or(self.custom_editor.take());
        if next.branch_prefix.value() == self.branch_prefix.value() {
            // With its cursor where it was.
            next.branch_prefix = self.branch_prefix.clone();
        }
        next.tab = self.tab;
        next.focus = self.focus;
        next.scroll = self.scroll.clone();
        next.page_rows = self.page_rows.clone();
        *self = next;
    }

    /// What the editor control says.
    pub fn editor_label(&self) -> String {
        match (EDITORS.get(self.editor_index), &self.custom_editor) {
            (Some((name, _)), _) => name.to_string(),
            (None, Some(command)) => {
                format!("{} (custom)", crate::util::truncate(command, 40))
            }
            (None, None) => String::new(),
        }
    }

    fn editor_command(&self) -> &str {
        match (EDITORS.get(self.editor_index), &self.custom_editor) {
            (None, Some(command)) => command,
            (known, _) => known.unwrap_or(&EDITORS[0]).1,
        }
    }

    fn editor_count(&self) -> usize {
        EDITORS.len() + usize::from(self.custom_editor.is_some())
    }

    /// The focus ring of the current page: the tab bar, the page's
    /// controls, then Save and Cancel.
    pub fn ring(&self) -> Vec<usize> {
        let page: &[usize] = if self.page_reachable() {
            self.tab.controls()
        } else {
            &[]
        };
        std::iter::once(Self::FOCUS_TABS)
            .chain(page.iter().copied())
            .chain([Self::FOCUS_SAVE, Self::FOCUS_CANCEL])
            .collect()
    }

    /// The fewest rows that show any section: its header and its control.
    pub const MIN_PAGE_ROWS: u16 = 1 + crate::modal::BUTTON_HEIGHT;

    /// Whether the page has room to show the focused section — any section.
    pub fn page_reachable(&self) -> bool {
        self.page_rows.get() >= Self::MIN_PAGE_ROWS
    }

    /// Show `tab`, with the focus on the tab bar: whatever was focused before
    /// may not be on the new page.
    pub fn select_tab(&mut self, tab: SettingsTab) {
        self.tab = tab;
        self.focus = Self::FOCUS_TABS;
        self.scroll.set(0);
    }

    /// Focus `index`, as a click does — only if the current page shows it.
    /// Returns whether it did.
    pub fn focus_control(&mut self, index: usize) -> bool {
        let shown = self.ring().contains(&index);
        if shown {
            self.focus = index;
        }
        shown
    }

    pub fn buttons_summary(&self) -> String {
        match self.custom_buttons.len() {
            0 => "No custom buttons configured".into(),
            1 => "1 custom button configured".into(),
            n => format!("{n} custom buttons configured"),
        }
    }

    fn to_settings(&self) -> Settings {
        Settings {
            default_editor: self.editor_command().to_string(),
            branch_prefix: self.branch_prefix.value().to_string(),
            theme_name: self.theme_slug.to_string(),
            custom_buttons: self.custom_buttons.clone(),
            remote_control: self.remote_control,
            agent_spinner: self.agent_spinner.to_string(),
            agent_spinner_ms: self.agent_spinner_ms,
            agent_terminal_progress: self.agent_terminal_progress,
            title_hostname: self.title_hostname,
            tab_tag_dim: self.tab_tag_dim,
            tab_icon_position: self.tab_icon_position.slug().to_string(),
            tab_separator: self.tab_separator.clone(),
            tab_separator_colour: self.tab_separator_colour.clone(),
            // Set by dragging the divider; there is no control for it here.
            sidebar_width: self.base.sidebar_width,
        }
    }

    /// The tab look this dialog would save, for its preview.
    pub fn tab_look(&self) -> crate::services::tmux_status::TabLook {
        crate::services::tmux_status::TabLook {
            dim: self.tab_tag_dim,
            position: self.tab_icon_position,
            separator: self.tab_separator.clone(),
            colour: self.tab_separator_colour.clone(),
        }
    }

    /// Closing without saving abandons any theme the picker applied — the
    /// live preview must not outlive the dialog it was previewed in.
    fn close_without_saving(&self) -> ModalOutcome {
        crate::theme::set_active(self.opened_with_theme);
        ModalOutcome::Close
    }

    pub(super) fn handle_key(&mut self, key: KeyEvent) -> ModalOutcome {
        if is_escape(key) {
            return self.close_without_saving();
        }
        // The terminal shrank under a focused control: it is not on screen,
        // so it must not take the key — the branch-prefix input would edit
        // text nobody can see. Back to the tab bar.
        if !self.ring().contains(&self.focus) {
            self.focus = Self::FOCUS_TABS;
        }
        // Ctrl+Left/Right turn the page from anywhere, the branch-prefix
        // input included — it has no use for them, and checking first means
        // it never sees them.
        if key.modifiers.contains(KeyModifiers::CONTROL)
            && matches!(key.code, KeyCode::Left | KeyCode::Right)
        {
            self.select_tab(self.tab.step(key.code == KeyCode::Right));
            return ModalOutcome::None;
        }
        if self.focus == Self::FOCUS_PREFIX && edit_input(&mut self.branch_prefix, key) {
            return ModalOutcome::None;
        }

        match (self.focus, key.code) {
            (Self::FOCUS_TABS, KeyCode::Left | KeyCode::Right) => {
                self.select_tab(self.tab.step(key.code == KeyCode::Right));
                return ModalOutcome::None;
            }
            (Self::FOCUS_EDITOR, KeyCode::Left) => {
                self.editor_index = wrap_dec(self.editor_index, self.editor_count());
                return ModalOutcome::None;
            }
            (Self::FOCUS_EDITOR, KeyCode::Right) => {
                self.editor_index = (self.editor_index + 1) % self.editor_count();
                return ModalOutcome::None;
            }
            // Auto → On → Off, and back the other way.
            (Self::FOCUS_PROGRESS, KeyCode::Right) => {
                self.agent_terminal_progress = match self.agent_terminal_progress {
                    None => Some(true),
                    Some(true) => Some(false),
                    Some(false) => None,
                };
                return ModalOutcome::None;
            }
            (Self::FOCUS_PROGRESS, KeyCode::Left) => {
                self.agent_terminal_progress = match self.agent_terminal_progress {
                    None => Some(false),
                    Some(false) => Some(true),
                    Some(true) => None,
                };
                return ModalOutcome::None;
            }
            (Self::FOCUS_TAB_POSITION, KeyCode::Left | KeyCode::Right) => {
                self.tab_icon_position = self.tab_icon_position.step(key.code == KeyCode::Right);
                return ModalOutcome::None;
            }
            _ => {}
        }

        let ring = self.ring();
        let mut position = ring.iter().position(|i| *i == self.focus).unwrap_or(0);
        if cycle_focus(&mut position, ring.len(), key) {
            self.focus = ring[position];
            return ModalOutcome::None;
        }

        match (self.focus, key.code) {
            // Into the page, rather than saving from the tab bar.
            (Self::FOCUS_TABS, KeyCode::Enter) => {
                if self.page_reachable() {
                    self.focus = self.tab.controls()[0];
                }
                ModalOutcome::None
            }
            // Enter toggles rather than saves: it is what a click sends, and a
            // click on a checkbox that closed the dialog would be a surprise.
            (Self::FOCUS_REMOTE_CONTROL, KeyCode::Enter | KeyCode::Char(' ')) => {
                self.remote_control = !self.remote_control;
                ModalOutcome::None
            }
            (Self::FOCUS_HOSTNAME, KeyCode::Enter | KeyCode::Char(' ')) => {
                self.title_hostname = !self.title_hostname;
                ModalOutcome::None
            }
            (Self::FOCUS_TAB_DIM, KeyCode::Enter | KeyCode::Char(' ')) => {
                self.tab_tag_dim = !self.tab_tag_dim;
                ModalOutcome::None
            }
            (Self::FOCUS_TAB_POSITION, KeyCode::Enter | KeyCode::Char(' ')) => {
                self.tab_icon_position = self.tab_icon_position.step(true);
                ModalOutcome::None
            }
            (Self::FOCUS_TAB_SEPARATOR, KeyCode::Enter) => {
                ModalOutcome::Push(Box::new(Modal::TabPicker(Box::new(TabPickerModal::new(
                    TabPickerKind::Separator,
                    self,
                )))))
            }
            (Self::FOCUS_TAB_COLOUR, KeyCode::Enter) => ModalOutcome::Push(Box::new(
                Modal::TabPicker(Box::new(TabPickerModal::new(TabPickerKind::Colour, self))),
            )),
            (Self::FOCUS_SPINNER, KeyCode::Enter) => {
                ModalOutcome::Push(Box::new(Modal::AgentPicker(AgentPickerModal::styles(
                    self.agent_spinner,
                    self.agent_spinner_ms,
                ))))
            }
            (Self::FOCUS_SPEED, KeyCode::Enter) => {
                ModalOutcome::Push(Box::new(Modal::AgentPicker(AgentPickerModal::speeds(
                    self.agent_spinner,
                    self.agent_spinner_ms,
                ))))
            }
            (Self::FOCUS_THEME, KeyCode::Enter) => {
                ModalOutcome::Push(Box::new(Modal::ThemePicker(ThemePickerModal::new())))
            }
            (Self::FOCUS_INTEGRATION, KeyCode::Enter) => ModalOutcome::Push(Box::new(
                Modal::ClaudeIntegration(ClaudeIntegrationModal::new()),
            )),
            (Self::FOCUS_MANAGE, KeyCode::Enter) => ModalOutcome::Push(Box::new(
                Modal::CustomButtons(CustomButtonsModal::new(self.custom_buttons.clone())),
            )),
            (Self::FOCUS_CANCEL, KeyCode::Enter) => self.close_without_saving(),
            (_, KeyCode::Enter) => ModalOutcome::Submit(ModalResult::SettingsSaved {
                from: Box::new(self.base.clone()),
                to: Box::new(self.to_settings()),
            }),
            _ => ModalOutcome::None,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::modal::test_support::{ctrl, key, saved};

    /// Settings with no control in the dialog ride through it: saving the
    /// dialog must not reset the sidebar width.
    #[test]
    fn saving_the_dialog_keeps_settings_it_has_no_control_for() {
        let settings = Settings {
            sidebar_width: 50,
            ..Settings::default()
        };
        let back = SettingsModal::new(&settings).to_settings();
        assert_eq!(back.sidebar_width, 50);
    }

    /// An editor that is not in the list is one more choice, and stays one
    /// after cycling away from it.
    #[test]
    fn a_custom_editor_is_a_choice_of_its_own() {
        let settings = Settings {
            default_editor: "zed --wait".into(),
            ..Settings::default()
        };
        let mut modal = SettingsModal::new(&settings);
        assert_eq!(modal.editor_label(), "zed --wait (custom)");
        assert_eq!(modal.to_settings().default_editor, "zed --wait");
        modal.focus = SettingsModal::FOCUS_EDITOR;
        modal.handle_key(key(KeyCode::Right));
        assert_eq!(modal.to_settings().default_editor, EDITORS[0].1);
        modal.handle_key(key(KeyCode::Left));
        assert_eq!(modal.to_settings().default_editor, "zed --wait");
        for _ in 0..=EDITORS.len() {
            modal.handle_key(key(KeyCode::Right));
        }
        assert_eq!(modal.editor_label(), "zed --wait (custom)", "full circle");

        // One from the list adds nothing to it.
        let mut modal = SettingsModal::new(&Settings::default());
        modal.focus = SettingsModal::FOCUS_EDITOR;
        for _ in 0..EDITORS.len() {
            assert!(!modal.editor_label().contains("custom"));
            modal.handle_key(key(KeyCode::Right));
        }
        assert_eq!(modal.to_settings(), modal.base);
    }

    #[test]
    fn settings_cycles_selects_and_saves() {
        let mut modal = SettingsModal::new(&Settings::default());
        modal.focus = SettingsModal::FOCUS_EDITOR;
        let start = modal.editor_index;
        modal.handle_key(key(KeyCode::Right));
        assert_ne!(modal.editor_index, start);
        modal.handle_key(key(KeyCode::Left));
        assert_eq!(modal.editor_index, start);

        modal.focus = SettingsModal::FOCUS_SAVE;
        match modal.handle_key(key(KeyCode::Enter)) {
            ModalOutcome::Submit(ModalResult::SettingsSaved { to: s, .. }) => {
                assert_eq!(s.default_editor, EDITORS[modal.editor_index].1);
            }
            other => panic!("unexpected outcome: {other:?}"),
        }
    }

    /// The dialog opens on General with the tab bar focused; Left/Right there
    /// turn the page (wrapping), and Tab walks only the page on show.
    #[test]
    fn settings_tabs_turn_and_each_page_has_its_own_ring() {
        let mut modal = SettingsModal::new(&Settings::default());
        assert_eq!(modal.tab, SettingsTab::General);
        assert_eq!(modal.focus, SettingsModal::FOCUS_TABS);

        modal.handle_key(key(KeyCode::Right));
        assert_eq!(modal.tab, SettingsTab::Appearance);
        modal.handle_key(key(KeyCode::Left));
        modal.handle_key(key(KeyCode::Left));
        assert_eq!(modal.tab, SettingsTab::Terminal, "Left wraps");

        for tab in SettingsTab::ALL {
            modal.select_tab(tab);
            let mut seen = vec![modal.focus];
            for _ in 0..modal.ring().len() - 1 {
                modal.handle_key(key(KeyCode::Tab));
                seen.push(modal.focus);
            }
            let mut expected = vec![SettingsModal::FOCUS_TABS];
            expected.extend(tab.controls());
            expected.extend([SettingsModal::FOCUS_SAVE, SettingsModal::FOCUS_CANCEL]);
            assert_eq!(seen, expected, "{tab:?}");
            modal.handle_key(key(KeyCode::Tab));
            assert_eq!(modal.focus, SettingsModal::FOCUS_TABS, "{tab:?} wraps");
            modal.handle_key(key(KeyCode::BackTab));
            assert_eq!(modal.focus, SettingsModal::FOCUS_CANCEL, "{tab:?} back");
        }

        // Enter on the tab bar goes into the page; it does not save.
        modal.select_tab(SettingsTab::Claude);
        assert!(matches!(
            modal.handle_key(key(KeyCode::Enter)),
            ModalOutcome::None
        ));
        assert_eq!(modal.focus, SettingsModal::FOCUS_INTEGRATION);

        // A click on a control of another page does not move the focus there.
        modal.focus_control(SettingsModal::FOCUS_EDITOR);
        assert_eq!(modal.focus, SettingsModal::FOCUS_INTEGRATION);
    }

    /// Ctrl+Left/Right turn the page from anywhere, the branch-prefix input
    /// included, without touching the text in it.
    #[test]
    fn settings_ctrl_arrows_turn_the_page_from_the_prefix_input() {
        let mut modal = SettingsModal::new(&Settings::default());
        modal.focus = SettingsModal::FOCUS_PREFIX;
        let before = modal.branch_prefix.value().to_string();
        assert!(matches!(
            modal.handle_key(ctrl(KeyCode::Right)),
            ModalOutcome::None
        ));
        assert_eq!(modal.tab, SettingsTab::Appearance);
        assert_eq!(modal.focus, SettingsModal::FOCUS_TABS);
        assert_eq!(modal.branch_prefix.value(), before);
        modal.handle_key(ctrl(KeyCode::Left));
        modal.handle_key(ctrl(KeyCode::Left));
        assert_eq!(modal.tab, SettingsTab::Terminal);

        // Through the whole Modal, which filters modified keys first.
        let mut wrapped = Modal::Settings(Box::new(SettingsModal::new(&Settings::default())));
        wrapped.handle_key(ctrl(KeyCode::Right));
        let Modal::Settings(m) = &wrapped else {
            unreachable!()
        };
        assert_eq!(m.tab, SettingsTab::Appearance);
    }

    /// The tab-look controls: the checkbox toggles, the position cycles both
    /// ways and on Enter, the pickers open, and Save carries all of it.
    #[test]
    fn settings_tab_controls_edit_and_save() {
        let mut modal = SettingsModal::new(&Settings::default());
        modal.select_tab(SettingsTab::Appearance);
        modal.focus = SettingsModal::FOCUS_TAB_DIM;
        modal.handle_key(key(KeyCode::Char(' ')));
        assert!(!modal.tab_tag_dim);
        modal.focus = SettingsModal::FOCUS_TAB_POSITION;
        modal.handle_key(key(KeyCode::Right));
        assert_eq!(modal.tab_icon_position.slug(), "end");
        modal.handle_key(key(KeyCode::Enter));
        assert_eq!(modal.tab_icon_position.slug(), "start");
        modal.handle_key(key(KeyCode::Left));
        assert_eq!(modal.tab_icon_position.slug(), "end");
        modal.focus = SettingsModal::FOCUS_TAB_SEPARATOR;
        assert!(matches!(
            modal.handle_key(key(KeyCode::Enter)),
            ModalOutcome::Push(m) if matches!(*m, Modal::TabPicker(ref p) if p.kind == TabPickerKind::Separator)
        ));
        modal.focus = SettingsModal::FOCUS_TAB_COLOUR;
        assert!(matches!(
            modal.handle_key(key(KeyCode::Enter)),
            ModalOutcome::Push(m) if matches!(*m, Modal::TabPicker(ref p) if p.kind == TabPickerKind::Colour)
        ));
        modal.focus = SettingsModal::FOCUS_SAVE;
        let settings = saved(modal.handle_key(key(KeyCode::Enter)));
        assert!(!settings.tab_tag_dim);
        assert_eq!(settings.tab_icon_position, "end");
        assert_eq!(settings.tab_separator, "|");
        assert_eq!(settings.tab_separator_colour, "colour75");
    }

    /// Edits on one page survive turning to another, and Save carries every
    /// page; the hostname checkbox toggles like Remote Control does.
    #[test]
    fn settings_edits_survive_tab_switches_and_save_together() {
        let mut modal = SettingsModal::new(&Settings::default());
        assert!(modal.title_hostname, "on unless the user turns it off");
        // General: the editor.
        modal.focus = SettingsModal::FOCUS_EDITOR;
        modal.handle_key(key(KeyCode::Right));
        let editor = EDITORS[modal.editor_index].1;
        // Terminal: hostname off, ring On.
        modal.select_tab(SettingsTab::Terminal);
        modal.focus = SettingsModal::FOCUS_HOSTNAME;
        modal.handle_key(key(KeyCode::Char(' ')));
        assert!(!modal.title_hostname);
        assert!(matches!(
            modal.handle_key(key(KeyCode::Enter)),
            ModalOutcome::None
        ));
        assert!(modal.title_hostname, "Enter toggles, it does not submit");
        modal.handle_key(key(KeyCode::Enter));
        modal.focus = SettingsModal::FOCUS_PROGRESS;
        modal.handle_key(key(KeyCode::Right));
        // Claude: Remote Control off.
        modal.select_tab(SettingsTab::Claude);
        modal.focus = SettingsModal::FOCUS_REMOTE_CONTROL;
        modal.handle_key(key(KeyCode::Enter));
        // Back to General: the editor change is still there.
        modal.select_tab(SettingsTab::General);
        assert_eq!(EDITORS[modal.editor_index].1, editor);

        modal.focus = SettingsModal::FOCUS_SAVE;
        let ModalOutcome::Submit(ModalResult::SettingsSaved { to: saved, .. }) =
            modal.handle_key(key(KeyCode::Enter))
        else {
            panic!("Save must submit the settings");
        };
        assert_eq!(saved.default_editor, editor);
        assert!(!saved.title_hostname);
        assert_eq!(saved.agent_terminal_progress, Some(true));
        assert!(!saved.remote_control);
        let reopened = SettingsModal::new(&saved);
        assert!(!reopened.title_hostname, "the dialog shows what was stored");
    }

    /// With no room for any section, the page's controls leave the focus
    /// ring, and a control focused before the terminal shrank gives the key
    /// to the tab bar instead of taking it unseen.
    #[test]
    fn settings_an_unseen_page_takes_no_keys() {
        let mut modal = SettingsModal::new(&Settings::default());
        modal.focus = SettingsModal::FOCUS_PREFIX;
        let before = modal.branch_prefix.value().to_string();
        modal.page_rows.set(SettingsModal::MIN_PAGE_ROWS - 1);
        assert_eq!(
            modal.ring(),
            vec![
                SettingsModal::FOCUS_TABS,
                SettingsModal::FOCUS_SAVE,
                SettingsModal::FOCUS_CANCEL
            ]
        );
        modal.handle_key(key(KeyCode::Char('x')));
        assert_eq!(
            modal.branch_prefix.value(),
            before,
            "typed into an unseen input"
        );
        assert_eq!(modal.focus, SettingsModal::FOCUS_TABS);
        // Enter on the tab bar has nowhere to go.
        assert!(matches!(
            modal.handle_key(key(KeyCode::Enter)),
            ModalOutcome::None
        ));
        assert_eq!(modal.focus, SettingsModal::FOCUS_TABS);
        modal.handle_key(key(KeyCode::Tab));
        assert_eq!(modal.focus, SettingsModal::FOCUS_SAVE);
        // A click on a page control is refused too.
        assert!(!modal.focus_control(SettingsModal::FOCUS_EDITOR));

        // Room again: the page is back in the ring.
        modal.page_rows.set(SettingsModal::MIN_PAGE_ROWS);
        assert!(modal.focus_control(SettingsModal::FOCUS_PREFIX));
    }

    /// Only the Appearance page animates, so only it asks for repaints.
    #[test]
    fn settings_ticks_only_where_the_spinner_shows() {
        let mut modal = Modal::Settings(Box::new(SettingsModal::new(&Settings::default())));
        assert!(!modal.tick(), "General holds still");
        if let Modal::Settings(m) = &mut modal {
            m.select_tab(SettingsTab::Appearance);
        }
        assert!(modal.tick());
    }

    /// A click on a control of a page no longer on show is refused, and says
    /// so, so the click does not go on to act on whatever has the focus.
    #[test]
    fn settings_refuses_focus_on_another_pages_control() {
        let mut modal = Modal::Settings(Box::new(SettingsModal::new(&Settings::default())));
        assert!(!modal.set_focus(SettingsModal::FOCUS_PROGRESS));
        assert!(modal.set_focus(SettingsModal::FOCUS_EDITOR));
    }

    /// A click on a tab selects its page, through the same `set_row` path the
    /// mouse uses.
    #[test]
    fn settings_a_tab_click_selects_its_page() {
        let mut modal = Modal::Settings(Box::new(SettingsModal::new(&Settings::default())));
        modal.set_focus(SettingsModal::FOCUS_TABS);
        modal.set_row(SettingsTab::Terminal.index());
        let Modal::Settings(m) = &modal else {
            unreachable!()
        };
        assert_eq!(m.tab, SettingsTab::Terminal);
        assert_eq!(m.focus, SettingsModal::FOCUS_TABS);
    }

    /// The Remote Control checkbox opens showing the stored value, toggles on
    /// Space and on Enter (a click sends Enter, and must not save and close),
    /// and Save carries whatever it shows.
    #[test]
    fn settings_toggles_and_saves_remote_control() {
        let mut modal = SettingsModal::new(&Settings::default());
        assert!(modal.remote_control, "on unless the user turns it off");

        modal.select_tab(SettingsTab::Claude);
        modal.focus = SettingsModal::FOCUS_REMOTE_CONTROL;
        assert!(matches!(
            modal.handle_key(key(KeyCode::Char(' '))),
            ModalOutcome::None
        ));
        assert!(!modal.remote_control);
        assert!(matches!(
            modal.handle_key(key(KeyCode::Enter)),
            ModalOutcome::None
        ));
        assert!(modal.remote_control, "Enter toggles, it does not submit");
        modal.handle_key(key(KeyCode::Enter));

        modal.focus = SettingsModal::FOCUS_SAVE;
        let ModalOutcome::Submit(ModalResult::SettingsSaved { to: saved, .. }) =
            modal.handle_key(key(KeyCode::Enter))
        else {
            panic!("Save must submit the settings");
        };
        assert!(!saved.remote_control);

        let reopened = SettingsModal::new(&saved);
        assert!(!reopened.remote_control, "the dialog shows what was stored");
    }

    /// A previewed theme must not outlive the dialog it was previewed in:
    /// closing Settings without saving restores the theme it opened with.
    #[test]
    fn cancelling_settings_abandons_a_previewed_theme() {
        let _guard = crate::theme::test_lock();
        crate::theme::set_active("forest-dark");

        let mut settings = SettingsModal::new(&Settings::default());
        // The picker previewed and committed a different slug into the dialog.
        crate::theme::set_active("dracula");
        settings.theme_slug = "dracula";

        assert!(matches!(
            settings.handle_key(key(KeyCode::Esc)),
            ModalOutcome::Close
        ));
        assert_eq!(crate::theme::active().slug, "forest-dark");
    }

    #[test]
    fn saving_settings_carries_the_chosen_theme() {
        let _guard = crate::theme::test_lock();
        let mut settings = SettingsModal::new(&Settings::default());
        settings.theme_slug = "nord";
        settings.focus = SettingsModal::FOCUS_SAVE;

        let ModalOutcome::Submit(ModalResult::SettingsSaved { to: saved, .. }) =
            settings.handle_key(key(KeyCode::Enter))
        else {
            panic!("Save must submit the settings");
        };
        assert_eq!(saved.theme_name, "nord");
    }
}
