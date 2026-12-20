//! User preferences and the runtime forest path.
//!
//! Preferences live in `~/.config/forestui/settings.json` (global). The forest
//! path is a CLI argument, not a setting, so multiple forests stay independent.

use crate::models::Settings;
use std::path::{Path, PathBuf};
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

/// Load settings, falling back to defaults for a missing or unreadable file.
pub fn load_settings() -> Settings {
    load_settings_from(&settings_path())
}

pub fn load_settings_from(path: &Path) -> Settings {
    let Ok(raw) = std::fs::read_to_string(path) else {
        return Settings::default();
    };
    serde_json::from_str(&raw).unwrap_or_default()
}

pub fn save_settings(settings: &Settings) -> std::io::Result<()> {
    save_settings_to(&settings_path(), settings)
}

pub fn save_settings_to(path: &Path, settings: &Settings) -> std::io::Result<()> {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)?;
    }
    let json = serde_json::to_string_pretty(settings)
        .map_err(|e| std::io::Error::new(std::io::ErrorKind::InvalidData, e))?;
    crate::util::write_atomically(path, &json)
}

/// Record whether the user opted out of the Claude integration, outside the
/// app (the `--claude-plugin` CLI). Refuses to touch a settings file that
/// exists but does not parse: loading that as defaults and saving would
/// silently reset every other setting.
pub fn set_claude_plugin_opted_out(opted_out: bool) -> Result<(), String> {
    set_claude_plugin_opted_out_in(&settings_path(), opted_out)
}

/// File-scoped form of [`set_claude_plugin_opted_out`], for testing.
pub fn set_claude_plugin_opted_out_in(path: &Path, opted_out: bool) -> Result<(), String> {
    let mut settings = match std::fs::read_to_string(path) {
        Ok(raw) => serde_json::from_str::<Settings>(&raw)
            .map_err(|e| format!("{} does not parse ({e}); left untouched", path.display()))?,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Settings::default(),
        Err(e) => return Err(format!("could not read {}: {e}", path.display())),
    };
    if settings.claude_plugin_opted_out == opted_out {
        return Ok(());
    }
    settings.claude_plugin_opted_out = opted_out;
    save_settings_to(path, &settings).map_err(|e| format!("could not save {}: {e}", path.display()))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The CLI's opt-out write keeps every other setting, creates a missing
    /// file, and refuses a corrupt one rather than resetting it.
    #[test]
    fn the_opt_out_write_keeps_everything_else() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("settings.json");
        set_claude_plugin_opted_out_in(&path, true).unwrap();
        assert!(load_settings_from(&path).claude_plugin_opted_out);

        let mut settings = load_settings_from(&path);
        settings.branch_prefix = "mine/".into();
        save_settings_to(&path, &settings).unwrap();
        set_claude_plugin_opted_out_in(&path, false).unwrap();
        let back = load_settings_from(&path);
        assert!(!back.claude_plugin_opted_out);
        assert_eq!(back.branch_prefix, "mine/");

        std::fs::write(&path, "{ not json").unwrap();
        assert!(set_claude_plugin_opted_out_in(&path, true).is_err());
        assert_eq!(std::fs::read_to_string(&path).unwrap(), "{ not json");

        // A file from before the flag existed loads as not opted out.
        std::fs::write(&path, "{\"branch_prefix\":\"x/\"}").unwrap();
        assert!(!load_settings_from(&path).claude_plugin_opted_out);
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
