//! Reading and writing forestui's own config files: `settings.json` and each
//! forest's `.forestui-config.json`.
//!
//! Each file carries a `config_version`, the number of migrations that shaped
//! it — a number of its own, unrelated to forestui's version. A file without
//! one is version 0.
//!
//! **Changing a saved shape means adding a migration (which bumps the version)
//! and a sample under `testdata/config/`.** A migration works on raw JSON and
//! must do no harm to a file that already has the new shape: an older forestui
//! still running can save a current file back without its version, so version 0
//! may hold newer data.
//!
//! Nothing here stops a start, and no original is overwritten before a copy of
//! it exists. What went wrong comes back as one line for the user.

use serde::Serialize;
use serde::de::DeserializeOwned;
use serde_json::{Map, Value};
use std::io;
use std::path::{Path, PathBuf};

/// One step from a version to the next, on the file's top-level object.
/// Missing and odd values are the file's right: leave them to be defaulted.
pub type Migration = fn(&mut Map<String, Value>);

const VERSION_KEY: &str = "config_version";

/// A config file this run has loaded and may write.
#[derive(Debug, Clone)]
pub struct ConfigFile {
    path: PathBuf,
    /// The version this build writes.
    version: u64,
    /// The original still needs a copy, under this suffix, before anything may
    /// be written over it.
    uncopied: Option<String>,
}

/// What a load came to.
pub struct Loaded<T> {
    pub file: ConfigFile,
    pub data: T,
    /// Something the user should know, for a notification once there is a UI.
    pub notice: Option<String>,
}

/// What a file is written as: its version ahead of its contents.
#[derive(Serialize)]
struct Versioned<'a, T> {
    config_version: u64,
    #[serde(flatten)]
    data: &'a T,
}

/// Load a config file, bringing one from another version up to (or back to)
/// this build's and saving it so. Never fails: at worst the data is `T`'s
/// default.
pub fn load<T: Default + Serialize + DeserializeOwned>(
    path: PathBuf,
    migrations: &[Migration],
) -> Loaded<T> {
    let mut file = ConfigFile::new(path, migrations);
    let bytes = match std::fs::read(&file.path) {
        Ok(bytes) => bytes,
        Err(error) if error.kind() == io::ErrorKind::NotFound => {
            return Loaded {
                file,
                data: T::default(),
                notice: None,
            };
        }
        Err(error) => return file.unreadable(T::default(), &error.to_string()),
    };
    let mut root = match serde_json::from_slice::<Value>(&bytes) {
        Ok(Value::Object(root)) => root,
        Ok(_) => return file.unreadable(T::default(), "not a JSON object"),
        Err(error) => return file.unreadable(T::default(), &error.to_string()),
    };

    // A version that is no version says as little as none.
    let found = root
        .remove(VERSION_KEY)
        .and_then(|v| v.as_u64())
        .unwrap_or(0);
    for migrate in migrations.iter().skip(found as usize) {
        migrate(&mut root);
    }
    let newer = found > file.version;
    let data = match serde_json::from_value(Value::Object(root.clone())) {
        Ok(data) => data,
        // A newer forestui may have changed what one key holds.
        Err(_) if newer => readable_part(root),
        Err(error) => return file.unreadable(readable_part(root), &error.to_string()),
    };
    if found == file.version {
        return Loaded {
            file,
            data,
            notice: None,
        };
    }

    let name = file.name();
    file.uncopied = Some(format!("v{found}.bak"));
    let saved = file.write(&data);
    let notice = match (newer, saved) {
        (false, Ok(_)) => None,
        (false, Err(error)) => Some(format!("Could not update {name}: {error}")),
        (true, Ok(copy)) => Some(format!(
            "{name} was saved by a newer forestui, so some of it may not apply here. \
             The original is kept{}",
            kept_as(copy)
        )),
        (true, Err(error)) => Some(format!(
            "{name} was saved by a newer forestui and could not be converted: {error}"
        )),
    };
    Loaded { file, data, notice }
}

impl ConfigFile {
    /// A file to write without having read it.
    pub fn new(path: PathBuf, migrations: &[Migration]) -> Self {
        Self {
            path,
            version: migrations.len() as u64,
            uncopied: None,
        }
    }

    /// Save, replacing the file in one step.
    pub fn save<T: Serialize>(&mut self, data: &T) -> io::Result<()> {
        self.write(data).map(|_| ())
    }

    /// [`Self::save`], and where the original was copied to, if it was.
    fn write<T: Serialize>(&mut self, data: &T) -> io::Result<Option<PathBuf>> {
        let json = serde_json::to_string_pretty(&Versioned {
            config_version: self.version,
            data,
        })
        .map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e))?;
        if let Some(parent) = self.path.parent() {
            std::fs::create_dir_all(parent)?;
        }
        let copy = self.copy_original()?;
        crate::util::write_atomically(&self.path, &json)?;
        Ok(copy)
    }

    /// The file could not be used, or not all of it. It stays as it is until
    /// the first save — a typo can still be fixed by hand — and is copied now.
    fn unreadable<T>(mut self, data: T, reason: &str) -> Loaded<T> {
        self.uncopied = Some("corrupt".into());
        let name = self.name();
        let notice = match self.copy_original() {
            Ok(copy) => format!(
                "{name} could not be read ({reason}). The original is kept{}",
                kept_as(copy)
            ),
            Err(error) => {
                format!("{name} could not be read ({reason}) and is left alone: {error}")
            }
        };
        Loaded {
            file: self,
            data,
            notice: Some(notice),
        }
    }

    /// Copy the original beside itself if that is still owed. Existing copies
    /// are never touched: one with the same contents will do, and otherwise
    /// the next free number is taken.
    fn copy_original(&mut self) -> io::Result<Option<PathBuf>> {
        let Some(suffix) = self.uncopied.clone() else {
            return Ok(None);
        };
        let copy = match std::fs::read(&self.path) {
            Ok(original) => Some(
                self.place_copy(&original, &suffix)
                    .map_err(|e| io::Error::other(format!("no backup could be made ({e})")))?,
            ),
            // Gone since: there is nothing left to lose.
            Err(error) if error.kind() == io::ErrorKind::NotFound => None,
            Err(error) => {
                return Err(io::Error::other(format!(
                    "no backup could be made ({error})"
                )));
            }
        };
        self.uncopied = None;
        Ok(copy)
    }

    fn place_copy(&self, original: &[u8], suffix: &str) -> io::Result<PathBuf> {
        let mut number = 1;
        loop {
            let mut name = self.path.as_os_str().to_owned();
            name.push(format!(".{suffix}"));
            if number > 1 {
                name.push(format!(".{number}"));
            }
            let copy = PathBuf::from(name);
            match create_private(&copy) {
                Ok(file) => {
                    if let Err(error) = self.fill_copy(file, original) {
                        let _ = std::fs::remove_file(&copy);
                        return Err(error);
                    }
                    return Ok(copy);
                }
                Err(error) if error.kind() == io::ErrorKind::AlreadyExists => {
                    if std::fs::read(&copy).is_ok_and(|bytes| bytes == original) {
                        return Ok(copy);
                    }
                    number += 1;
                }
                Err(error) => return Err(error),
            }
        }
    }

    fn fill_copy(&self, mut file: std::fs::File, original: &[u8]) -> io::Result<()> {
        use io::Write;
        file.write_all(original)?;
        // Whoever may read the config may read its copy, and nobody else.
        if let Ok(meta) = std::fs::metadata(&self.path) {
            let _ = file.set_permissions(meta.permissions());
        }
        // On disk before the original is replaced, its folder entry included.
        file.sync_all()?;
        if let Some(folder) = self.path.parent().and_then(|p| std::fs::File::open(p).ok()) {
            let _ = folder.sync_all();
        }
        Ok(())
    }

    fn name(&self) -> String {
        file_name(&self.path)
    }
}

fn file_name(path: &Path) -> String {
    path.file_name()
        .map(|n| n.to_string_lossy().to_string())
        .unwrap_or_else(|| path.display().to_string())
}

fn kept_as(copy: Option<PathBuf>) -> String {
    copy.map(|path| format!(" as {}", file_name(&path)))
        .unwrap_or_default()
}

/// Create a file that must not exist yet, readable by nobody else.
fn create_private(path: &Path) -> io::Result<std::fs::File> {
    let mut options = std::fs::OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    options.open(path)
}

/// What can be read of an object that does not fit as a whole: each key on its
/// own, and of a list the entries that fit. One odd repository must not cost
/// the others.
fn readable_part<T: Default + DeserializeOwned>(root: Map<String, Value>) -> T {
    let fits = |key: &str, value: &Value| {
        let mut alone = Map::new();
        alone.insert(key.to_string(), value.clone());
        serde_json::from_value::<T>(Value::Object(alone)).is_ok()
    };
    let mut kept = Map::new();
    for (key, value) in root {
        if fits(&key, &value) {
            kept.insert(key, value);
        } else if let Value::Array(entries) = value {
            let entries: Vec<Value> = entries
                .into_iter()
                .filter(|entry| fits(&key, &Value::Array(vec![entry.clone()])))
                .collect();
            if !entries.is_empty() {
                kept.insert(key, Value::Array(entries));
            }
        }
    }
    serde_json::from_value(Value::Object(kept)).unwrap_or_default()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::models::{AppStateData, CustomClaudeButton, Repository, Settings};
    use crate::models::{Workspace, Worktree};
    use crate::services::settings::MIGRATIONS as SETTINGS;
    use crate::state::MIGRATIONS as STATE;
    use serde_json::json;
    use std::os::unix::fs::PermissionsExt;

    /// A small config of its own for the mechanics: `items` was `things` in
    /// version 1 and a comma-separated `list` in version 0.
    #[derive(Debug, Default, PartialEq, serde::Serialize, serde::Deserialize)]
    struct Fake {
        #[serde(default)]
        items: Vec<String>,
        #[serde(default)]
        size: u8,
    }

    const FAKE: &[Migration] = &[
        |root| {
            if let Some(Value::String(list)) = root.remove("list") {
                let things: Vec<&str> = list.split(',').collect();
                root.insert("things".into(), json!(things));
            }
        },
        |root| {
            if let Some(things) = root.remove("things") {
                root.insert("items".into(), things);
            }
        },
    ];

    fn fake(items: &[&str], size: u8) -> Fake {
        Fake {
            items: items.iter().map(|s| s.to_string()).collect(),
            size,
        }
    }

    fn with(text: &str) -> (tempfile::TempDir, PathBuf) {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("c.json");
        std::fs::write(&path, text).unwrap();
        (dir, path)
    }

    fn read(path: &Path) -> String {
        std::fs::read_to_string(path).unwrap()
    }

    fn json_of(path: &Path) -> Value {
        serde_json::from_str(&read(path)).unwrap()
    }

    /// Every file in the folder, by name.
    fn files(dir: &tempfile::TempDir) -> Vec<String> {
        let mut names: Vec<String> = std::fs::read_dir(dir.path())
            .unwrap()
            .flatten()
            .map(|e| e.file_name().to_string_lossy().to_string())
            .collect();
        names.sort();
        names
    }

    /// Whether folder permissions bind this user (they do not bind root).
    fn readonly(dir: &Path) -> bool {
        std::fs::set_permissions(dir, std::fs::Permissions::from_mode(0o555)).unwrap();
        std::fs::write(dir.join("probe"), "").is_err()
    }

    fn writable(dir: &Path) {
        std::fs::set_permissions(dir, std::fs::Permissions::from_mode(0o755)).unwrap();
    }

    #[test]
    fn an_old_file_goes_through_every_migration_in_order() {
        let original = r#"{"list": "a,b", "size": 3}"#;
        let (dir, path) = with(original);
        let loaded = load::<Fake>(path.clone(), FAKE);
        assert_eq!(loaded.data, fake(&["a", "b"], 3));
        assert_eq!(loaded.notice, None, "a migration that works is silent");
        assert_eq!(
            json_of(&path),
            json!({"config_version": 2, "items": ["a", "b"], "size": 3})
        );
        assert_eq!(read(&dir.path().join("c.json.v0.bak")), original);

        // From the middle of the chain, only what is missing runs.
        let (dir, path) = with(r#"{"config_version": 1, "things": ["x"], "list": "no"}"#);
        assert_eq!(load::<Fake>(path, FAKE).data, fake(&["x"], 0));
        assert_eq!(files(&dir), ["c.json", "c.json.v1.bak"]);
    }

    #[test]
    fn loading_a_current_file_writes_nothing() {
        let original = r#"{ "size": 7,  "config_version": 2 }"#;
        let (dir, path) = with(original);
        for _ in 0..2 {
            let loaded = load::<Fake>(path.clone(), FAKE);
            assert_eq!(loaded.data, fake(&[], 7));
            assert_eq!(loaded.notice, None);
        }
        assert_eq!(read(&path), original, "byte for byte");
        assert_eq!(files(&dir), ["c.json"]);
    }

    #[test]
    fn loading_twice_changes_nothing_more() {
        let (dir, path) = with(r#"{"list": "a"}"#);
        let first = load::<Fake>(path.clone(), FAKE).data;
        let (saved, names) = (read(&path), files(&dir));
        assert_eq!(load::<Fake>(path.clone(), FAKE).data, first);
        assert_eq!(read(&path), saved);
        assert_eq!(files(&dir), names);
    }

    #[test]
    fn a_missing_file_is_a_silent_fresh_start() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("deep/c.json");
        let mut loaded = load::<Fake>(path.clone(), FAKE);
        assert_eq!(loaded.data, Fake::default());
        assert_eq!(loaded.notice, None);
        assert!(files(&dir).is_empty());
        loaded.file.save(&fake(&["n"], 1)).unwrap();
        assert_eq!(
            read(&path).lines().nth(1),
            Some("  \"config_version\": 2,"),
            "the version comes first"
        );
    }

    #[test]
    fn a_corrupt_file_is_copied_before_it_can_be_replaced() {
        for bad in ["{\"size\": 3", "", "[1, 2]", "null"] {
            let (dir, path) = with(bad);
            let mut loaded = load::<Fake>(path.clone(), FAKE);
            assert_eq!(loaded.data, Fake::default());
            assert!(loaded.notice.unwrap().contains("c.json.corrupt"), "{bad:?}");
            assert_eq!(read(&path), bad, "left for the user to fix");
            loaded.file.save(&fake(&[], 9)).unwrap();
            assert_eq!(read(&dir.path().join("c.json.corrupt")), bad);
            assert_eq!(load::<Fake>(path, FAKE).data, fake(&[], 9));
        }
        let (dir, path) = with("");
        std::fs::write(&path, [0xff, 0xfe, 0x00]).unwrap();
        assert!(load::<Fake>(path, FAKE).notice.is_some(), "not even text");
        assert_eq!(files(&dir), ["c.json", "c.json.corrupt"]);
    }

    /// Starting again on the same broken file must not pile up copies, and a
    /// second, different breakage must not replace the first one's.
    #[test]
    fn existing_copies_are_never_overwritten() {
        let (dir, path) = with("one");
        load::<Fake>(path.clone(), FAKE);
        load::<Fake>(path.clone(), FAKE);
        assert_eq!(files(&dir), ["c.json", "c.json.corrupt"]);
        std::fs::write(&path, "two").unwrap();
        let notice = load::<Fake>(path.clone(), FAKE).notice.unwrap();
        assert!(notice.contains("c.json.corrupt.2"), "{notice}");
        assert_eq!(read(&dir.path().join("c.json.corrupt")), "one");
        assert_eq!(read(&dir.path().join("c.json.corrupt.2")), "two");

        // The same for a migration's.
        let (dir, path) = with(r#"{"list": "new"}"#);
        std::fs::write(dir.path().join("c.json.v0.bak"), "mine").unwrap();
        load::<Fake>(path, FAKE);
        assert_eq!(read(&dir.path().join("c.json.v0.bak")), "mine");
        assert_eq!(
            read(&dir.path().join("c.json.v0.bak.2")),
            r#"{"list": "new"}"#
        );
    }

    #[test]
    fn a_newer_file_loads_what_this_build_understands() {
        let original = r#"{"config_version": 9, "items": ["a", {"name": "b"}, "c"],
                           "size": {"w": 1}, "new": true}"#;
        let (dir, path) = with(original);
        let loaded = load::<Fake>(path.clone(), FAKE);
        assert_eq!(loaded.data, fake(&["a", "c"], 0));
        let notice = loaded.notice.unwrap();
        assert!(
            notice.contains("newer") && notice.contains("c.json.v9.bak"),
            "{notice}"
        );
        assert_eq!(read(&dir.path().join("c.json.v9.bak")), original);
        assert_eq!(json_of(&path)["config_version"], 2);
        assert_eq!(load::<Fake>(path, FAKE).notice, None, "said once");
    }

    #[test]
    fn a_value_of_the_wrong_type_costs_only_itself() {
        let original = r#"{"config_version": 2, "items": ["a"], "size": "big"}"#;
        let (dir, path) = with(original);
        let loaded = load::<Fake>(path.clone(), FAKE);
        assert_eq!(loaded.data, fake(&["a"], 0));
        assert!(loaded.notice.unwrap().contains("c.json.corrupt"));
        assert_eq!(read(&path), original);
        assert_eq!(read(&dir.path().join("c.json.corrupt")), original);
    }

    /// No version, as far as anyone can tell: the migrations do no harm to a
    /// file that is current after all.
    #[test]
    fn a_version_of_the_wrong_type_is_version_zero() {
        for version in ["\"2\"", "-1", "1.5", "null", "[]"] {
            let (dir, path) = with(&format!(
                r#"{{"config_version": {version}, "items": ["a"]}}"#
            ));
            let loaded = load::<Fake>(path.clone(), FAKE);
            assert_eq!(loaded.data, fake(&["a"], 0), "{version}");
            assert_eq!(json_of(&path)["config_version"], 2);
            assert_eq!(files(&dir), ["c.json", "c.json.v0.bak"]);
        }
    }

    #[test]
    fn without_a_copy_the_original_is_never_replaced() {
        for original in [r#"{"list": "a"}"#, "broken"] {
            let (dir, path) = with(original);
            if !readonly(dir.path()) {
                return;
            }
            let mut loaded = load::<Fake>(path.clone(), FAKE);
            assert!(loaded.notice.unwrap().contains("no backup"), "said once");
            assert!(loaded.file.save(&fake(&[], 1)).is_err());
            assert_eq!(read(&path), original);
            // The folder is writable again: the copy still comes first.
            writable(dir.path());
            loaded.file.save(&fake(&[], 1)).unwrap();
            let names = files(&dir);
            assert_eq!(names.len(), 2, "{names:?}");
            assert_eq!(read(&dir.path().join(&names[1])), original);
        }
    }

    #[test]
    fn an_unreadable_file_is_left_alone() {
        let (dir, path) = with(r#"{"config_version": 2, "size": 1}"#);
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o000)).unwrap();
        if std::fs::read(&path).is_ok() {
            return;
        }
        let mut loaded = load::<Fake>(path.clone(), FAKE);
        assert_eq!(loaded.data, Fake::default());
        assert!(loaded.notice.is_some());
        assert!(loaded.file.save(&fake(&[], 2)).is_err());
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600)).unwrap();
        assert_eq!(json_of(&path)["size"], 1);
        assert_eq!(files(&dir), ["c.json"]);
    }

    #[test]
    fn a_symlinked_config_stays_a_link() {
        let dir = tempfile::tempdir().unwrap();
        let dotfiles = tempfile::tempdir().unwrap();
        let real = dotfiles.path().join("real.json");
        std::fs::write(&real, r#"{"list": "a"}"#).unwrap();
        std::fs::set_permissions(&real, std::fs::Permissions::from_mode(0o640)).unwrap();
        let path = dir.path().join("c.json");
        std::os::unix::fs::symlink(&real, &path).unwrap();
        load::<Fake>(path.clone(), FAKE);
        assert!(path.is_symlink());
        assert_eq!(json_of(&real)["config_version"], 2);
        let copy = dir.path().join("c.json.v0.bak");
        assert_eq!(read(&copy), r#"{"list": "a"}"#);
        let mode = std::fs::metadata(&copy).unwrap().permissions().mode();
        assert_eq!(mode & 0o777, 0o640, "no wider than the original");
    }

    // -------------------------------------------------- the two real files

    /// Every field set, none left to its default: a field added to a saved
    /// struct does not compile here until it is given a value.
    fn every_setting() -> Settings {
        Settings {
            default_editor: "nvim".into(),
            branch_prefix: "me/".into(),
            theme_name: "nord".into(),
            custom_buttons: vec![CustomClaudeButton {
                label: "Opus".into(),
                prefix: "opus".into(),
                command: "claude --model opus".into(),
            }],
            remote_control: false,
            agent_spinner: "circles".into(),
            agent_spinner_ms: 200,
            agent_terminal_progress: Some(true),
            title_hostname: false,
            tab_tag_dim: false,
            tab_icon_position: "end".into(),
            tab_separator: "›".into(),
            tab_separator_colour: "colour140".into(),
            sidebar_width: 48,
        }
    }

    fn id(n: u8) -> uuid::Uuid {
        uuid::Uuid::from_bytes([n; 16])
    }

    fn a_full_state() -> AppStateData {
        let at = "2026-08-01T10:00:00Z".parse().unwrap();
        AppStateData {
            repositories: vec![Repository {
                id: id(1),
                name: "api".into(),
                source_path: "~/work/api".into(),
                worktrees: vec![Worktree {
                    id: id(2),
                    name: "login".into(),
                    branch: "feat/login".into(),
                    path: "/home/me/forest/api/login".into(),
                    is_archived: true,
                    sort_order: Some(2),
                    last_modified: at,
                    base_branch: Some("origin/main".into()),
                    created_from_ref: Some("0123abc".into()),
                }],
            }],
            pinned_sessions: [("~/work/api".to_string(), vec![id(3).to_string()])].into(),
            workspaces: vec![Workspace {
                id: id(4),
                name: "acme".into(),
                path: "/home/me/acme".into(),
            }],
        }
    }

    /// Every key path of a value with the type it holds.
    fn shape(value: &Value, at: &str, out: &mut Vec<String>) {
        match value {
            Value::Object(map) => {
                for (key, value) in map {
                    shape(value, &format!("{at}.{key}"), out);
                }
            }
            Value::Array(entries) => {
                for entry in entries {
                    shape(entry, &format!("{at}[]"), out);
                }
            }
            Value::Null => out.push(format!("{at}: null")),
            Value::Bool(_) => out.push(format!("{at}: bool")),
            Value::Number(_) => out.push(format!("{at}: number")),
            Value::String(_) => out.push(format!("{at}: string")),
        }
        out.sort();
        out.dedup();
    }

    /// Every version's sample loads into exactly `full`, and the newest one has
    /// the shape this build writes.
    ///
    /// Failing here means a saved struct changed: add a migration to that
    /// file's list and a sample for the new version. Edit the newest sample
    /// instead only while no release has written that version yet.
    fn check_samples<T: Default + Serialize + DeserializeOwned>(
        file: &str,
        migrations: &[Migration],
        full: &T,
    ) {
        let samples = Path::new(env!("CARGO_MANIFEST_DIR")).join("testdata/config");
        let full = serde_json::to_value(full).unwrap();
        for version in 0..=migrations.len() {
            let sample = read(&samples.join(format!("{file}.v{version}.json")));
            let (_dir, path) = with(&sample);
            let loaded = load::<T>(path.clone(), migrations);
            assert_eq!(loaded.notice, None);
            assert_eq!(
                serde_json::to_value(&loaded.data).unwrap(),
                full,
                "{file} version {version} lost something"
            );
            let mut saved = json_of(&path);
            assert_eq!(saved["config_version"], migrations.len());
            if version == migrations.len() {
                let (mut recorded, mut written) = (Vec::new(), Vec::new());
                shape(&json_of(&path), "", &mut recorded);
                loaded.file.clone().save(&loaded.data).unwrap();
                saved = json_of(&path);
                shape(&saved, "", &mut written);
                assert_eq!(recorded, written, "{file}'s saved shape changed");
            }
            saved.as_object_mut().unwrap().remove("config_version");
            assert_eq!(saved, full, "{file} version {version} as saved");
        }
    }

    #[test]
    fn every_settings_sample_loads_intact() {
        check_samples("settings", SETTINGS, &every_setting());
    }

    #[test]
    fn every_state_sample_loads_intact() {
        check_samples("state", STATE, &a_full_state());
    }

    /// An older forestui still open can save the current shape back without a
    /// version, or start from a file with nothing in it.
    #[test]
    fn migrations_do_no_harm() {
        fn check<T: Default + Serialize + DeserializeOwned>(migrations: &[Migration], full: &T) {
            let current = serde_json::to_value(full).unwrap();
            for migrate in migrations {
                let mut root = current.as_object().unwrap().clone();
                migrate(&mut root);
                assert_eq!(Value::Object(root), current);
                migrate(&mut Map::new());
                let odd = current.as_object().unwrap().keys();
                let mut odd: Map<_, _> = odd.map(|k| (k.clone(), json!({"x": [1]}))).collect();
                migrate(&mut odd);
            }
        }
        check(SETTINGS, &every_setting());
        check(STATE, &a_full_state());
    }

    /// One repository written by hand without a path does not cost the rest.
    #[test]
    fn a_broken_repository_costs_only_itself() {
        let mut data = serde_json::to_value(a_full_state()).unwrap();
        data["repositories"]
            .as_array_mut()
            .unwrap()
            .push(json!({"name": "no path"}));
        let (dir, path) = with(&data.to_string());
        let loaded = load::<AppStateData>(path, STATE);
        assert_eq!(loaded.data.repositories.len(), 1);
        assert_eq!(loaded.data.workspaces.len(), 1);
        assert_eq!(loaded.data.pinned_sessions.len(), 1);
        assert!(loaded.notice.is_some());
        assert_eq!(files(&dir), ["c.json", "c.json.corrupt"]);
    }
}
