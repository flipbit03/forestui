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
//! Nothing here stops a start, and the first original of each older version, and
//! every broken one, is copied before it is overwritten. What went wrong comes back as one line for the user.

use serde::Serialize;
use serde::de::DeserializeOwned;
use serde_json::{Map, Value, json};
use std::io;
use std::path::{Path, PathBuf};

/// One step from a version to the next, on the file's top-level object.
/// Missing and odd values are the file's right: leave them to be defaulted.
pub type Migration = fn(&mut Map<String, Value>);

const VERSION_KEY: &str = "config_version";

/// The suffix of a copy of a file that could not be used.
const CORRUPT: &str = "corrupt";

/// A config file this run has loaded and may write.
#[derive(Debug, Clone)]
pub struct ConfigFile {
    path: PathBuf,
    /// Their number is the version this build writes.
    migrations: &'static [Migration],
    original: Original,
}

/// What stands between a write and the file it would replace.
#[derive(Debug, Clone, PartialEq)]
enum Original {
    /// Ours, in this build's shape.
    Current,
    /// Needs a copy under this suffix first.
    Uncopied(String),
    /// Could not be read nor copied, and the user was told it is left alone.
    /// That holds for the whole run, whatever becomes possible later: this
    /// run's data was made without it.
    LeftAlone(String),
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
    migrations: &'static [Migration],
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
    let (found, data) = match file.parse(&bytes) {
        Ok(parsed) => parsed,
        Err((rest, reason)) => return file.unreadable(rest, &reason),
    };
    if found == file.version() {
        return Loaded {
            file,
            data,
            notice: None,
        };
    }
    let newer = found > file.version();

    // Another forestui starting at the same moment got here first: what counts
    // is what it saved.
    if std::fs::read(&file.path).is_ok_and(|now| now != bytes) {
        return load(file.path, migrations);
    }
    let name = file.name();
    file.original = Original::Uncopied(format!("v{found}.bak"));
    let saved = file.write(&data);
    let notice = match (newer, saved) {
        (false, Ok(_)) => None,
        // An earlier one's copy is kept instead, which says nothing of this one.
        (true, Ok(None)) => Some(format!(
            "{name} was saved by a newer forestui, so some of it may not apply here"
        )),
        (false, Err(error)) => Some(format!("Could not update {name}: {error}")),
        (true, Ok(copy)) => Some(format!(
            "{name} was saved by a newer forestui, so some of it may not apply here. \
             The original is kept{}",
            kept_as(copy, &file.path)
        )),
        (true, Err(error)) => Some(format!(
            "{name} was saved by a newer forestui and could not be converted: {error}"
        )),
    };
    Loaded { file, data, notice }
}

impl ConfigFile {
    /// A file to write without having read it.
    pub fn new(path: PathBuf, migrations: &'static [Migration]) -> Self {
        Self {
            path,
            migrations,
            original: Original::Current,
        }
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    fn version(&self) -> u64 {
        self.migrations.len() as u64
    }

    /// The version a file has and what it says, in this build's shape. Or, for
    /// one that cannot be used as it is, what can be made of it and why.
    fn parse<T: Default + DeserializeOwned>(&self, bytes: &[u8]) -> Result<(u64, T), (T, String)> {
        let mut root = match serde_json::from_slice::<Value>(bytes) {
            Ok(Value::Object(root)) => root,
            Ok(_) => return Err((T::default(), "not a JSON object".into())),
            Err(error) => return Err((T::default(), error.to_string())),
        };
        // A version that is no version says as little as none.
        let found = root.remove(VERSION_KEY).map_or(0, |v| version_in(&v));
        for migrate in self.migrations.iter().skip(found as usize) {
            migrate(&mut root);
        }
        match serde_json::from_value(Value::Object(root.clone())) {
            Ok(data) => Ok((found, data)),
            // A newer forestui may have changed what one key holds.
            Err(_) if found > self.version() => Ok((found, readable_part(root))),
            Err(error) => Err((readable_part(root), error.to_string())),
        }
    }

    /// What the file says now, for a file that other forestuis write too.
    /// Nothing is written, and nothing comes back for a file that is missing,
    /// broken or half-written. What a later save owes the file is settled by
    /// what it holds now, not by what it held at the start.
    pub fn reread<T: Default + DeserializeOwned>(&mut self) -> Option<T> {
        let bytes = std::fs::read(&self.path).ok()?;
        match self.parse(&bytes) {
            Ok((found, data)) => {
                self.original = if found == self.version() {
                    Original::Current
                } else {
                    Original::Uncopied(format!("v{found}.bak"))
                };
                Some(data)
            }
            Err(_) => {
                if !matches!(self.original, Original::LeftAlone(_)) {
                    self.original = Original::Uncopied(CORRUPT.into());
                }
                None
            }
        }
    }

    /// Save, replacing the file in one step.
    pub fn save<T: Serialize>(&mut self, data: &T) -> io::Result<()> {
        self.write(data).map(|_| ())
    }

    /// [`Self::save`], and where the original was copied to, if it was.
    fn write<T: Serialize>(&mut self, data: &T) -> io::Result<Option<PathBuf>> {
        let json = serde_json::to_string_pretty(&Versioned {
            config_version: self.version(),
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

    /// The file could not be used, or not all of it. It is copied now and stays
    /// as it is until the first save, which looks again: the user may have
    /// repaired it by hand meanwhile, and that text needs a copy too.
    fn unreadable<T>(mut self, data: T, reason: &str) -> Loaded<T> {
        let owed = Original::Uncopied(CORRUPT.into());
        self.original = owed.clone();
        let name = self.name();
        let notice = match self.copy_original() {
            Ok(copy) => {
                self.original = owed;
                format!(
                    "{name} could not be read ({reason}). The original is kept{}. \
                     Quit forestui before repairing it",
                    kept_as(copy, &self.path)
                )
            }
            Err(error) => {
                self.original = Original::LeftAlone(error.to_string());
                format!("{name} could not be read ({reason}) and is left alone: {error}")
            }
        };
        Loaded {
            file: self,
            data,
            notice: Some(notice),
        }
    }

    /// Copy the original beside itself if that is still owed.
    fn copy_original(&mut self) -> io::Result<Option<PathBuf>> {
        let suffix = match &self.original {
            Original::Current => return Ok(None),
            Original::LeftAlone(reason) => return Err(io::Error::other(reason.clone())),
            Original::Uncopied(suffix) => suffix.clone(),
        };
        let copy = match std::fs::read(&self.path) {
            Ok(original) => self.place_copy(&original, &suffix),
            // Gone since: there is nothing left to lose.
            Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(None),
            Err(error) => Err(error),
        };
        match copy {
            Ok(copy) => {
                self.original = Original::Current;
                Ok(copy)
            }
            Err(error) => Err(io::Error::other(format!(
                "no backup could be made ({error})"
            ))),
        }
    }

    /// Beside the config, or beside the file it links to where the link's own
    /// folder takes none.
    fn place_copy(&self, original: &[u8], suffix: &str) -> io::Result<Option<PathBuf>> {
        self.place_copy_at(&self.path, original, suffix).or_else(
            |error| match std::fs::canonicalize(&self.path) {
                Ok(real) if real != self.path => self.place_copy_at(&real, original, suffix),
                _ => Err(error),
            },
        )
    }

    /// Existing copies are never touched. One per version is enough, the first:
    /// for a different one there is nothing to name. Files broken by hand hold
    /// text found nowhere else, so each different one gets the next free number.
    fn place_copy_at(
        &self,
        beside: &Path,
        original: &[u8],
        suffix: &str,
    ) -> io::Result<Option<PathBuf>> {
        let mut number = 1;
        loop {
            let mut name = beside.as_os_str().to_owned();
            name.push(format!(".{suffix}"));
            if number > 1 {
                name.push(format!(".{number}"));
            }
            let copy = PathBuf::from(name);
            match create_private(&copy) {
                Ok(file) => {
                    if let Err(error) = self.fill_copy(file, original, &copy) {
                        let _ = std::fs::remove_file(&copy);
                        return Err(error);
                    }
                    return Ok(Some(copy));
                }
                Err(error) if error.kind() == io::ErrorKind::AlreadyExists => {
                    if std::fs::read(&copy).is_ok_and(|bytes| bytes == original) {
                        return Ok(Some(copy));
                    }
                    if suffix != CORRUPT {
                        return Ok(None);
                    }
                    number += 1;
                }
                Err(error) => return Err(error),
            }
        }
    }

    fn fill_copy(&self, mut file: std::fs::File, original: &[u8], copy: &Path) -> io::Result<()> {
        use io::Write;
        file.write_all(original)?;
        // Whoever may read the config may read its copy, and nobody else.
        if let Ok(meta) = std::fs::metadata(&self.path) {
            let _ = file.set_permissions(meta.permissions());
        }
        // On disk before the original is replaced, its folder entry included.
        file.sync_all()?;
        if let Some(folder) = copy.parent().and_then(|p| std::fs::File::open(p).ok()) {
            let _ = folder.sync_all();
        }
        Ok(())
    }

    fn name(&self) -> String {
        file_name(&self.path)
    }
}

/// The version a value names; none if it names none.
fn version_in(value: &Value) -> u64 {
    // Past 64 bits JSON numbers arrive as floats: absurd, but surely newer.
    let huge = value.as_f64().is_some_and(|v| v >= u64::MAX as f64);
    value.as_u64().unwrap_or(if huge { u64::MAX } else { 0 })
}

fn file_name(path: &Path) -> String {
    path.file_name()
        .map(|n| n.to_string_lossy().to_string())
        .unwrap_or_else(|| path.display().to_string())
}

fn kept_as(copy: Option<PathBuf>, config: &Path) -> String {
    copy.map(|copy| {
        if copy.parent() == config.parent() {
            format!(" as {}", file_name(&copy))
        } else {
            format!(" as {}", copy.display())
        }
    })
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

/// What can be read of an object that does not fit as a whole. One odd
/// repository must not cost the others, nor one odd worktree its repository.
fn readable_part<T: Default + DeserializeOwned>(root: Map<String, Value>) -> T {
    let fits = |value: &Value| serde_json::from_value::<T>(value.clone()).is_ok();
    mend(Value::Object(root), &fits)
        .and_then(|value| serde_json::from_value(value).ok())
        .unwrap_or_default()
}

/// A value without the parts that keep it from fitting, or nothing if that
/// cannot be had.
fn mend(value: Value, fits: &dyn Fn(&Value) -> bool) -> Option<Value> {
    if fits(&value) {
        return Some(value);
    }
    let mended = match value {
        Value::Array(entries) => Value::Array(
            entries
                .into_iter()
                .filter_map(|entry| mend(entry, &|e| fits(&json!([e]))))
                .collect(),
        ),
        Value::Object(map) => {
            // If it fits with everything in it emptied, the fault is further
            // in: refill it part by part. Otherwise keep the keys that fit on
            // their own.
            let hollow: Map<String, Value> = map
                .iter()
                .map(|(key, value)| (key.clone(), emptied(value)))
                .collect();
            let base = if fits(&Value::Object(hollow.clone())) {
                hollow
            } else {
                Map::new()
            };
            let mut kept = base.clone();
            for (key, value) in map {
                let mended = mend(value, &|v| {
                    let mut one = base.clone();
                    one.insert(key.clone(), v.clone());
                    fits(&Value::Object(one))
                });
                if let Some(value) = mended {
                    kept.insert(key, value);
                }
            }
            Value::Object(kept)
        }
        _ => return None,
    };
    fits(&mended).then_some(mended)
}

fn emptied(value: &Value) -> Value {
    match value {
        Value::Array(_) => json!([]),
        Value::Object(_) => json!({}),
        other => other.clone(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::models::{AppStateData, CustomClaudeButton, Repository, Settings};
    use crate::models::{Workspace, Worktree};
    use crate::services::settings::MIGRATIONS as SETTINGS;
    use crate::state::MIGRATIONS as STATE;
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
        assert_eq!(files(&dir), ["c.json", "c.json.v0.bak"]);
    }

    /// Two forestuis of different versions side by side convert the file back
    /// and forth: one copy per version, the first, and never a wrong claim
    /// about where this one went.
    #[test]
    fn only_the_first_copy_of_a_version_is_kept() {
        let (dir, path) = with(r#"{"config_version": 9, "size": 1}"#);
        std::fs::write(dir.path().join("c.json.v9.bak.2"), "older release's").unwrap();
        load::<Fake>(path.clone(), FAKE);
        std::fs::write(&path, r#"{"config_version": 9, "size": 2}"#).unwrap();
        let loaded = load::<Fake>(path.clone(), FAKE);
        assert_eq!(loaded.data, fake(&[], 2));
        let notice = loaded.notice.unwrap();
        assert!(
            notice.contains("newer") && !notice.contains(".bak"),
            "{notice}"
        );
        assert_eq!(
            files(&dir),
            ["c.json", "c.json.v9.bak", "c.json.v9.bak.2"],
            "none added, none removed"
        );
        assert_eq!(json_of(&dir.path().join("c.json.v9.bak"))["size"], 1);
    }

    #[test]
    fn rereading_writes_nothing_and_takes_only_a_whole_file() {
        let (dir, path) = with(r#"{"config_version": 2, "size": 1}"#);
        let mut file = load::<Fake>(path.clone(), FAKE).file;
        for (text, says) in [
            (r#"{"config_version": 2, "size": 5}"#, Some(fake(&[], 5))),
            (r#"{"config_version": 2, "si"#, None),
            ("", None),
            (r#"{"config_version": 2, "size": "big"}"#, None),
            (r#"{"list": "a"}"#, Some(fake(&["a"], 0))),
        ] {
            std::fs::write(&path, text).unwrap();
            assert_eq!(file.reread::<Fake>(), says, "{text}");
            assert_eq!(read(&path), text);
        }
        // The last one is another version's: a save copies it first.
        file.save(&fake(&["b"], 0)).unwrap();
        assert_eq!(files(&dir), ["c.json", "c.json.v0.bak"]);
        // Whole again, it is no longer owed a copy as a broken one.
        std::fs::write(&path, "{").unwrap();
        assert_eq!(file.reread::<Fake>(), None);
        std::fs::write(&path, r#"{"config_version": 2}"#).unwrap();
        assert!(file.reread::<Fake>().is_some());
        file.save(&fake(&[], 3)).unwrap();
        assert_eq!(files(&dir), ["c.json", "c.json.v0.bak"]);
        std::fs::remove_file(&path).unwrap();
        assert_eq!(file.reread::<Fake>(), None);
    }

    /// Nothing at the end of the link is a fresh start; without its folder a
    /// save says so and leaves the link.
    #[test]
    fn a_link_to_nothing_is_never_replaced() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("c.json");
        std::os::unix::fs::symlink("dotfiles/c.json", &path).unwrap();
        let mut loaded = load::<Fake>(path.clone(), FAKE);
        assert_eq!((loaded.data, loaded.notice), (Fake::default(), None));
        let error = loaded.file.save(&fake(&[], 1)).unwrap_err().to_string();
        assert!(error.contains("dotfiles"), "{error}");
        std::fs::create_dir(dir.path().join("dotfiles")).unwrap();
        loaded.file.save(&fake(&[], 1)).unwrap();
        assert!(path.is_symlink());
        assert_eq!(json_of(&dir.path().join("dotfiles/c.json"))["size"], 1);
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
        for (original, saves_later) in [(r#"{"list": "a"}"#, true), ("broken", false)] {
            let (dir, path) = with(original);
            if !readonly(dir.path()) {
                return;
            }
            let mut loaded = load::<Fake>(path.clone(), FAKE);
            assert!(loaded.notice.unwrap().contains("no backup"), "said once");
            assert!(loaded.file.save(&fake(&[], 1)).is_err());
            assert_eq!(read(&path), original);
            writable(dir.path());
            let saved = loaded.file.save(&fake(&["a"], 1));
            assert_eq!(saved.is_ok(), saves_later, "{original}");
            if saves_later {
                // Nothing was lost in the load: the copy still comes first.
                assert_eq!(read(&dir.path().join("c.json.v0.bak")), original);
            } else {
                // "Left alone" was said, so it holds until the next start.
                assert_eq!(read(&path), original);
                assert_eq!(files(&dir), ["c.json"]);
            }
        }
    }

    #[test]
    fn a_repair_by_hand_is_copied_before_it_is_replaced() {
        let (dir, path) = with("{ broken");
        let mut loaded = load::<Fake>(path.clone(), FAKE);
        assert!(loaded.notice.unwrap().contains("Quit forestui"));
        let repaired = r#"{"config_version": 2, "size": 5}"#;
        std::fs::write(&path, repaired).unwrap();
        loaded.file.save(&fake(&[], 1)).unwrap();
        assert_eq!(read(&dir.path().join("c.json.corrupt")), "{ broken");
        assert_eq!(read(&dir.path().join("c.json.corrupt.2")), repaired);
        // From here on the file is this run's own.
        loaded.file.save(&fake(&[], 2)).unwrap();
        assert_eq!(files(&dir).len(), 3);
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
        assert!(
            loaded.file.save(&fake(&[], 2)).is_err(),
            "for the whole run"
        );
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

    #[test]
    fn a_link_in_a_read_only_folder_keeps_its_copy_beside_the_real_file() {
        let dir = tempfile::tempdir().unwrap();
        let dotfiles = tempfile::tempdir().unwrap();
        let real = dotfiles.path().join("real.json");
        std::fs::write(&real, r#"{"list": "a"}"#).unwrap();
        let path = dir.path().join("c.json");
        std::os::unix::fs::symlink(&real, &path).unwrap();
        if !readonly(dir.path()) {
            return;
        }
        // Said with its folder, or nobody would find it.
        std::fs::write(&real, "broken").unwrap();
        let notice = load::<Fake>(path.clone(), FAKE).notice.unwrap();
        let copy = dotfiles.path().join("real.json.corrupt");
        assert!(notice.contains(&*copy.to_string_lossy()), "{notice}");
        std::fs::remove_file(copy).unwrap();
        std::fs::write(&real, r#"{"list": "a"}"#).unwrap();
        let mut loaded = load::<Fake>(path, FAKE);
        assert_eq!(loaded.notice, None);
        loaded.file.save(&fake(&["b"], 0)).unwrap();
        writable(dir.path());
        assert_eq!(files(&dotfiles), ["real.json", "real.json.v0.bak"]);
        assert_eq!(json_of(&real)["items"], json!(["b"]));
    }

    #[test]
    fn a_version_past_64_bits_is_a_newer_one() {
        let (_dir, path) = with(r#"{"config_version": 99999999999999999999999, "size": 1}"#);
        let loaded = load::<Fake>(path, FAKE);
        assert_eq!(loaded.data, fake(&[], 1));
        assert!(loaded.notice.unwrap().contains("newer"));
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
                    sort_order: Some(5_000_000_000),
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

    /// Every version's sample loads with everything it can say, and the newest
    /// one has the shape this build writes.
    ///
    /// Failing here means a saved struct changed: add a migration to that
    /// file's list, a sample for the new version, and a step to `without` that
    /// takes out of `full` what the version before could not say — a new field
    /// back to its default, usually. Older samples stay as they are. Edit the
    /// newest sample instead only while no release has written that version.
    fn check_samples<T: Default + Serialize + DeserializeOwned>(
        file: &str,
        migrations: &'static [Migration],
        mut full: T,
        without: &[fn(&mut T)],
    ) {
        assert_eq!(without.len(), migrations.len(), "one step per migration");
        let whole = serde_json::to_value(&full).unwrap();
        // A field left at its default would hide its own loss.
        for (key, default) in serde_json::to_value(T::default())
            .unwrap()
            .as_object()
            .unwrap()
        {
            assert_ne!(whole[key], *default, "{key} needs a value of its own");
        }
        let samples = Path::new(env!("CARGO_MANIFEST_DIR")).join("testdata/config");
        for version in (0..=migrations.len()).rev() {
            if let Some(take_out) = without.get(version) {
                take_out(&mut full);
            }
            let expected = serde_json::to_value(&full).unwrap();
            let sample = read(&samples.join(format!("{file}.v{version}.json")));
            let (_dir, path) = with(&sample);
            let loaded = load::<T>(path.clone(), migrations);
            assert_eq!(loaded.notice, None);
            assert_eq!(
                serde_json::to_value(&loaded.data).unwrap(),
                expected,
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
            assert_eq!(saved, expected, "{file} version {version} as saved");
        }
    }

    #[test]
    fn every_settings_sample_loads_intact() {
        // What each version could not say yet, oldest first.
        let without: &[fn(&mut Settings)] = &[|_| {}];
        // A field left out of the file while empty would be missing from the
        // recorded shape too, and nobody would be told.
        let skips = include_str!("../models.rs").contains("skip_serializing");
        assert!(!skips, "write every field, empty or not");
        check_samples("settings", SETTINGS, every_setting(), without);
    }

    #[test]
    fn every_state_sample_loads_intact() {
        let without: &[fn(&mut AppStateData)] = &[|_| {}];
        check_samples("state", STATE, a_full_state(), without);
    }

    /// A key nobody wrote is defaulted, never an unreadable file.
    #[test]
    fn a_missing_key_costs_nothing_else() {
        fn check<T: Default + Serialize + DeserializeOwned>(full: &T) {
            let full = serde_json::to_value(full).unwrap();
            for key in full.as_object().unwrap().keys() {
                let mut root = full.clone();
                root.as_object_mut().unwrap().remove(key);
                assert!(serde_json::from_value::<T>(root).is_ok(), "without {key}");
            }
        }
        check(&every_setting());
        check(&a_full_state());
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

    /// Further in, too: what is wrong inside a repository or a list of pins
    /// costs that one entry.
    #[test]
    fn a_broken_worktree_or_pin_costs_only_itself() {
        let mut data = serde_json::to_value(a_full_state()).unwrap();
        let trees = data["repositories"][0]["worktrees"].as_array_mut().unwrap();
        trees.push(json!({"name": 7}));
        data["pinned_sessions"]["~/work/api"]
            .as_array_mut()
            .unwrap()
            .push(json!(5));
        data["pinned_sessions"]["odd"] = json!("no list");
        let (_dir, path) = with(&data.to_string());
        let loaded = load::<AppStateData>(path, STATE);
        assert_eq!(
            serde_json::to_value(&loaded.data).unwrap(),
            serde_json::to_value(a_full_state()).unwrap()
        );
        assert!(loaded.notice.is_some());
    }
}
