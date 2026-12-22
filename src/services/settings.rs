//! User preferences and the runtime forest path.
//!
//! Preferences live in `~/.config/forestui/settings.json` (global). The forest
//! path is a CLI argument, not a setting, so multiple forests stay independent.

use super::config_file::{self, ConfigFile, Loaded, Migration};
use crate::models::Settings;
use std::path::PathBuf;
use std::sync::{OnceLock, RwLock};

static FOREST_PATH: OnceLock<RwLock<PathBuf>> = OnceLock::new();

fn forest_cell() -> &'static RwLock<PathBuf> {
    FOREST_PATH.get_or_init(|| RwLock::new(default_forest_path()))
}

pub fn default_forest_path() -> PathBuf {
    crate::util::home_dir().join("forest")
}

/// Set the runtime forest path. `None` restores the default `~/forest`.
pub fn set_forest_path(path: Option<&str>) {
    let resolved = match path {
        None => default_forest_path(),
        Some(p) => crate::util::expand_and_resolve(p),
    };
    if let Ok(mut guard) = forest_cell().write() {
        *guard = resolved;
    }
}

pub fn get_forest_path() -> PathBuf {
    forest_cell()
        .read()
        .map(|p| p.clone())
        .unwrap_or_else(|_| default_forest_path())
}

pub fn settings_path() -> PathBuf {
    crate::util::home_dir()
        .join(".config")
        .join("forestui")
        .join("settings.json")
}

/// How older settings files become current ones; see [`config_file`].
pub const MIGRATIONS: &[Migration] = &[
    // 0 → 1: the version itself.
    |_| {},
];

/// The settings file, which every running forestui reads and writes.
#[derive(Debug)]
pub struct SettingsFile {
    file: ConfigFile,
    /// What it said when it was last read or written, to tell what others
    /// changed since from what this run holds and could not save.
    seen: Settings,
}

/// Load the user's settings, defaults where there are none, with anything the
/// user should be told about it.
pub fn load_settings() -> (SettingsFile, Settings, Option<String>) {
    load_from(settings_path())
}

pub fn load_from(path: PathBuf) -> (SettingsFile, Settings, Option<String>) {
    let Loaded { file, data, notice } = config_file::load::<Settings>(path, MIGRATIONS);
    let seen = data.clone();
    (SettingsFile { file, seen }, data, notice)
}

impl SettingsFile {
    pub fn path(&self) -> &std::path::Path {
        self.file.path()
    }

    /// `current` with what the file has gained since it was last looked at. A
    /// file that is missing, broken or half-written changes nothing.
    pub fn catch_up(&mut self, current: &Settings) -> Settings {
        let Some(now) = self.file.reread::<Settings>() else {
            return current.clone();
        };
        let caught_up = current.with_change(&self.seen, &now);
        self.seen = now;
        caught_up
    }

    pub fn save(&mut self, settings: &Settings) -> std::io::Result<()> {
        self.file.save(settings)?;
        self.seen = settings.clone();
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::Path;

    fn load_settings_from(path: &Path) -> Settings {
        config_file::load(path.to_path_buf(), MIGRATIONS).data
    }

    fn save_settings_to(path: &Path, settings: &Settings) -> std::io::Result<()> {
        ConfigFile::new(path.to_path_buf(), MIGRATIONS).save(settings)
    }

    #[test]
    fn missing_file_yields_defaults() {
        let s = load_settings_from(Path::new("/nonexistent/settings.json"));
        assert_eq!(s.default_editor, "vim");
        assert_eq!(s.branch_prefix, "feat/");
    }

    #[test]
    fn partial_file_fills_defaults() {
        let dir = tempfile::tempdir().unwrap();
        let p = dir.path().join("settings.json");
        std::fs::write(&p, r#"{"default_editor": "nvim"}"#).unwrap();
        let s = load_settings_from(&p);
        assert_eq!(s.default_editor, "nvim");
        assert_eq!(s.theme_name, "forest-dark");
        assert!(s.custom_buttons.is_empty());
        // A file from before the checkbox existed turns Remote Control on:
        // an update picks it up without anyone opening Settings.
        assert!(s.remote_control);
        // Likewise the hostname in the terminal title.
        assert!(s.title_hostname);
    }

    #[test]
    fn title_hostname_roundtrips() {
        let dir = tempfile::tempdir().unwrap();
        let p = dir.path().join("settings.json");
        assert!(Settings::default().title_hostname, "on for a new install");
        let s = Settings {
            title_hostname: false,
            ..Settings::default()
        };
        save_settings_to(&p, &s).unwrap();
        let raw = std::fs::read_to_string(&p).unwrap();
        assert!(raw.contains("\"title_hostname\": false"), "{raw}");
        assert!(!load_settings_from(&p).title_hostname);
    }

    #[test]
    fn remote_control_roundtrips() {
        let dir = tempfile::tempdir().unwrap();
        let p = dir.path().join("settings.json");
        assert!(Settings::default().remote_control, "on for a new install");

        // Unticking is the one way to turn it off, and it has to stick: the
        // `false` is written out and read back rather than defaulted over.
        let s = Settings {
            remote_control: false,
            ..Settings::default()
        };
        save_settings_to(&p, &s).unwrap();
        let raw = std::fs::read_to_string(&p).unwrap();
        assert!(raw.contains("\"remote_control\": false"), "{raw}");
        assert!(!load_settings_from(&p).remote_control);
    }

    /// Keys this build no longer has — the old `theme` and `default_terminal`
    /// — must not stop a file from loading, or an update would throw away the
    /// user's settings; they are dropped on the next save.
    #[test]
    fn retired_keys_load_and_are_dropped_on_save() {
        let dir = tempfile::tempdir().unwrap();
        let p = dir.path().join("settings.json");
        std::fs::write(
            &p,
            r#"{"default_editor": "nvim", "default_terminal": "", "theme": "dark",
                "theme_name": "nord", "custom_buttons": []}"#,
        )
        .unwrap();
        let s = load_settings_from(&p);
        assert_eq!(s.default_editor, "nvim");
        assert_eq!(s.theme_name, "nord", "the file loaded, not the defaults");

        save_settings_to(&p, &s).unwrap();
        let raw = std::fs::read_to_string(&p).unwrap();
        assert!(!raw.contains("default_terminal"), "{raw}");
        assert!(!raw.contains("\"theme\""), "{raw}");
    }

    #[test]
    fn roundtrip_keeps_field_names() {
        let dir = tempfile::tempdir().unwrap();
        let p = dir.path().join("settings.json");
        let s = Settings {
            default_editor: "hx".into(),
            ..Settings::default()
        };
        save_settings_to(&p, &s).unwrap();
        let raw = std::fs::read_to_string(&p).unwrap();
        assert!(raw.contains("\"default_editor\""));
        assert!(raw.contains("\"branch_prefix\""));
        assert!(raw.contains("\"custom_buttons\""));
        assert_eq!(load_settings_from(&p).default_editor, "hx");
    }
}
