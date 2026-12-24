//! Installing the Claude Code plugin that names a session after its tmux window.
//!
//! The plugin is a directory forestui owns end to end: a manifest, a hooks
//! declaration and one shell script. Claude Code discovers plugin directories
//! under `<config>/skills/` on its own, so installing writes nothing into the
//! user's `settings.json` and cannot disturb hooks they configured themselves —
//! plugin hooks and settings hooks both run.
//!
//! Enabling and disabling is Claude's own business (`claude plugin
//! enable|disable`), which is why nothing here edits `enabledPlugins`.

use crate::util;
use std::path::{Path, PathBuf};

pub const PLUGIN_NAME: &str = "forestui-integration";

/// The files that make up the plugin, relative to its directory. Shipped inside
/// the binary so an install is never a download and never a partial checkout.
const ASSETS: &[(&str, &str)] = &[
    (
        ".claude-plugin/plugin.json",
        include_str!("../../assets/claude-plugin/plugin.json"),
    ),
    (
        "hooks/hooks.json",
        include_str!("../../assets/claude-plugin/hooks.json"),
    ),
    (
        "hooks/tmux-title.sh",
        include_str!("../../assets/claude-plugin/tmux-title.sh"),
    ),
    (
        "hooks/heartbeat.sh",
        include_str!("../../assets/claude-plugin/heartbeat.sh"),
    ),
];

/// The list of events that call the scripts.
const HOOKS: &str = "hooks/hooks.json";

/// The files that have to be executable — Claude runs them as commands.
const EXECUTABLES: &[&str] = &["hooks/tmux-title.sh", "hooks/heartbeat.sh"];

/// Bumped whenever a shipped file changes, so an install by an older forestui
/// is recognised as old. Skipping the bump makes two builds with different
/// bytes overwrite each other's install on every start.
const SHIPPED_VERSION: &str = "8";

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Status {
    NotInstalled,
    /// Every shipped file is present and byte-identical to this build's copy.
    Installed,
    /// An older forestui installed this.
    Outdated {
        installed: String,
    },
    /// This build's version, but not its files: one is missing or holds
    /// something else. The files are forestui's own, so it puts them back.
    Damaged,
    /// A *newer* forestui installed this — the user is running two builds,
    /// say a branch beside a release. Not outdated: "upgrading" from here
    /// would install the older hooks over the newer ones. Left alone unless
    /// the user explicitly overwrites it.
    Newer {
        installed: String,
    },
}

impl Status {
    pub fn label(&self) -> String {
        match self {
            Status::NotInstalled => "Not installed".to_string(),
            Status::Installed => "Installed".to_string(),
            Status::Outdated { installed } => {
                format!("Installed at version {installed}, this build ships {SHIPPED_VERSION}")
            }
            Status::Damaged => "Needs reinstalling".to_string(),
            Status::Newer { installed } => {
                format!(
                    "Installed at version {installed}, newer than this build's {SHIPPED_VERSION}"
                )
            }
        }
    }
}

/// What forestui does about the integration by itself at startup (issue
/// #76): it installs and updates itself, so liveness and agent status work
/// without anyone visiting Settings.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AutoAction {
    Install,
    Update,
    Nothing,
}

/// The environment variable that lets a source build (`0.0.0`) install by
/// itself — `scripts/sandbox.sh` sets it, against its private Claude config.
pub const AUTO_INSTALL_ENV: &str = "FORESTUI_PLUGIN_AUTO_INSTALL";

/// The whole decision, pure:
///
/// - no Claude on this machine: nothing to integrate with;
/// - a source build: never, unless [`AUTO_INSTALL_ENV`] opts it in — a
///   `cargo run` in a checkout must not rewrite the user's real install;
/// - not installed: install, unless the user uninstalled it (`opted_out`);
/// - an older forestui's install, or files that are not this build's:
///   update;
/// - current, or installed by a *newer* forestui: leave it. Two builds side
///   by side must not take turns overwriting each other.
pub fn auto_action(
    status: &Status,
    opted_out: bool,
    claude_detected: bool,
    source_build: bool,
    env_opt_in: bool,
) -> AutoAction {
    if !claude_detected || (source_build && !env_opt_in) {
        return AutoAction::Nothing;
    }
    match status {
        Status::NotInstalled if opted_out => AutoAction::Nothing,
        Status::NotInstalled => AutoAction::Install,
        Status::Outdated { .. } | Status::Damaged => AutoAction::Update,
        Status::Installed | Status::Newer { .. } => AutoAction::Nothing,
    }
}

/// Where the opt-out is kept: a file of its own, present when the user
/// uninstalled the integration. Not a `settings.json` key — a forestui that
/// is already running holds its settings in memory and saves them whole, so
/// a `--claude-plugin uninstall` in another terminal would be written back
/// over and the next launch would reinstall.
pub fn opt_out_path() -> PathBuf {
    util::home_dir()
        .join(".config")
        .join("forestui")
        .join("claude-plugin-opted-out")
}

/// Whether the user uninstalled the integration, so forestui must not install
/// it again by itself.
pub fn opted_out() -> bool {
    opt_out_path().exists()
}

/// Record (or clear) the opt-out: uninstalling sets it, installing by hand
/// clears it.
pub fn set_opted_out(opted_out: bool) -> Result<(), String> {
    set_opted_out_at(&opt_out_path(), opted_out)
}

/// Path-scoped form of [`set_opted_out`], for testing.
pub fn set_opted_out_at(path: &Path, opted_out: bool) -> Result<(), String> {
    if opted_out {
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent)
                .map_err(|e| format!("could not create {}: {e}", parent.display()))?;
        }
        util::write_atomically(
            path,
            "The forestui Claude integration was uninstalled; forestui will not install it again by itself.\n",
        )
        .map_err(|e| format!("could not write {}: {e}", path.display()))
    } else {
        match std::fs::remove_file(path) {
            Ok(()) => Ok(()),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
            Err(e) => Err(format!("could not remove {}: {e}", path.display())),
        }
    }
}

/// Whether this build installs the integration by itself.
fn auto_install_enabled() -> bool {
    !crate::version::is_source_build() || std::env::var(AUTO_INSTALL_ENV).is_ok_and(|v| v == "1")
}

/// One line saying whether the integration installs itself here, for the
/// Settings page and `--claude-plugin status` alike.
pub fn auto_install_summary(opted_out: bool) -> &'static str {
    if opted_out {
        "Automatic install: off — you uninstalled it."
    } else if !auto_install_enabled() {
        "Automatic install: off in source builds."
    } else {
        "Automatic install: on — forestui installs and updates it."
    }
}

/// Whether Claude Code is on this machine: a `claude` on `PATH`, or the
/// global state file a Claude that ran here writes. Never the config folder
/// alone — forestui creates `projects/` and `sessions/` in it to watch them,
/// so after one launch it would exist on a machine that never had Claude.
pub fn claude_detected() -> bool {
    let config = claude_config_dir();
    std::env::var_os("PATH")
        .is_some_and(|path| std::env::split_paths(&path).any(|dir| dir.join("claude").is_file()))
        || config.join(".claude.json").is_file()
        || config.join(".credentials.json").is_file()
        || util::home_dir().join(".claude.json").is_file()
}

/// Run [`auto_action`] for real and report what was done, for one startup
/// notification: `Ok(None)` when nothing was. Blocking — it hashes the
/// installed files and may write them — so it runs off the UI loop.
pub fn auto_install() -> Result<Option<String>, String> {
    let status = status();
    let opted_out = opted_out();
    let env_opt_in = std::env::var(AUTO_INSTALL_ENV).is_ok_and(|v| v == "1");
    let source_build = crate::version::is_source_build();
    let message = match auto_action(
        &status,
        opted_out,
        claude_detected(),
        source_build,
        env_opt_in,
    ) {
        AutoAction::Nothing => return Ok(None),
        AutoAction::Install => {
            install(true)?;
            "Claude integration installed — it takes effect in Claude sessions started from now on"
                .to_string()
        }
        AutoAction::Update => {
            // Asked before the files it is about are replaced.
            let restart = needs_restart(&plugin_dir());
            install(true)?;
            update_message(&status, restart)
        }
    };
    Ok(Some(message))
}

/// Whether replacing the install in `dir` leaves running Claudes behind. They
/// run the scripts from disk, so a new one counts from the next turn on; but
/// the list of events that call them is read once, when a session starts.
fn needs_restart(dir: &Path) -> bool {
    let events = |raw: &str| serde_json::from_str::<serde_json::Value>(raw).ok();
    let shipped = ASSETS
        .iter()
        .find(|(rel, _)| *rel == HOOKS)
        .and_then(|(_, contents)| events(contents));
    let installed = std::fs::read_to_string(dir.join(HOOKS))
        .ok()
        .and_then(|raw| events(&raw));
    installed != shipped
}

fn update_message(was: &Status, restart: bool) -> String {
    let done = match was {
        Status::Damaged => "Claude integration repaired".to_string(),
        _ => format!("Claude integration upgraded (to v{SHIPPED_VERSION})"),
    };
    if restart {
        format!("{done}, restart running Claudes to get all of it")
    } else {
        done
    }
}

/// Where Claude Code keeps its configuration. `CLAUDE_CONFIG_DIR` wins so that
/// installing lands wherever Claude will actually read from.
pub fn claude_config_dir() -> PathBuf {
    match std::env::var("CLAUDE_CONFIG_DIR") {
        Ok(dir) if !dir.trim().is_empty() => util::expanduser(dir.trim()),
        _ => util::home_dir().join(".claude"),
    }
}

pub fn plugin_dir() -> PathBuf {
    claude_config_dir().join("skills").join(PLUGIN_NAME)
}

pub fn status() -> Status {
    status_in(&plugin_dir())
}

/// Directory-scoped form of [`status`], for testing.
pub fn status_in(dir: &Path) -> Status {
    if !dir.join(".claude-plugin/plugin.json").exists() {
        return Status::NotInstalled;
    }
    let installed = installed_version(dir);
    if installed.as_deref() != Some(SHIPPED_VERSION) {
        let installed = installed.unwrap_or_else(|| "unknown".to_string());
        if is_newer(&installed, SHIPPED_VERSION) {
            return Status::Newer { installed };
        }
        return Status::Outdated { installed };
    }

    let intact = ASSETS.iter().all(|(rel, shipped)| {
        std::fs::read(dir.join(rel)).is_ok_and(|found| found == shipped.as_bytes())
    });
    if intact {
        Status::Installed
    } else {
        Status::Damaged
    }
}

/// Whether an installed plugin version is ahead of this build's. Versions are
/// plain integers; anything unparseable is not newer, so a corrupt install
/// still reads as outdated and gets repaired.
fn is_newer(installed: &str, shipped: &str) -> bool {
    match (
        installed.trim().parse::<u64>(),
        shipped.trim().parse::<u64>(),
    ) {
        (Ok(installed), Ok(shipped)) => installed > shipped,
        _ => false,
    }
}

fn installed_version(dir: &Path) -> Option<String> {
    let raw = std::fs::read_to_string(dir.join(".claude-plugin/plugin.json")).ok()?;
    let parsed: serde_json::Value = serde_json::from_str(&raw).ok()?;
    Some(parsed.get("version")?.as_str()?.to_string())
}

/// The paths an install touches, for showing the user before it happens.
pub fn planned_paths() -> Vec<PathBuf> {
    let dir = plugin_dir();
    ASSETS.iter().map(|(rel, _)| dir.join(rel)).collect()
}

/// The shipped files, relative to the plugin directory. Shown under the
/// directory rather than as absolute paths: three absolute paths that differ
/// only in their last component are three identical lines once a dialog has
/// truncated them.
pub fn asset_names() -> Vec<&'static str> {
    ASSETS.iter().map(|(rel, _)| *rel).collect()
}

/// Write this build's plugin. `replace_newer` lets it take the place of one a
/// newer forestui installed.
pub fn install(replace_newer: bool) -> Result<(), String> {
    install_in(&plugin_dir(), replace_newer)
}

/// Directory-scoped form of [`install`], for testing.
pub fn install_in(dir: &Path, replace_newer: bool) -> Result<(), String> {
    // Installing over a newer build's hooks is a downgrade: only when asked.
    if let Status::Newer { installed } = status_in(dir)
        && !replace_newer
    {
        return Err(format!(
            "{} was installed by a newer forestui (version {installed}). Re-install to replace it with this build's.",
            dir.display()
        ));
    }

    for (rel, contents) in ASSETS {
        let target = dir.join(rel);
        if let Some(parent) = target.parent() {
            std::fs::create_dir_all(parent)
                .map_err(|e| format!("could not create {}: {e}", parent.display()))?;
        }
        util::write_atomically(&target, contents)
            .map_err(|e| format!("could not write {}: {e}", target.display()))?;
    }
    for rel in EXECUTABLES {
        make_executable(&dir.join(rel))?;
    }
    Ok(())
}

pub fn uninstall() -> Result<(), String> {
    uninstall_in(&plugin_dir())
}

/// Directory-scoped form of [`uninstall`], for testing.
///
/// Refuses to remove a directory that does not look like this plugin, so a
/// mis-set `CLAUDE_CONFIG_DIR` cannot turn an uninstall into a recursive
/// delete of something else.
pub fn uninstall_in(dir: &Path) -> Result<(), String> {
    if !dir.exists() {
        return Ok(());
    }
    let manifest = std::fs::read_to_string(dir.join(".claude-plugin/plugin.json"))
        .map_err(|_| format!("{} is not a forestui plugin directory", dir.display()))?;
    // Parsed, not substring-matched: this guards a recursive delete, and
    // "forestui-integration-fork" contains our name without being ours.
    let named_ours = serde_json::from_str::<serde_json::Value>(&manifest)
        .ok()
        .and_then(|v| v.get("name")?.as_str().map(str::to_string))
        .is_some_and(|name| name == PLUGIN_NAME);
    if !named_ours {
        return Err(format!(
            "{} holds a different plugin; refusing to remove it",
            dir.display()
        ));
    }
    std::fs::remove_dir_all(dir).map_err(|e| format!("could not remove {}: {e}", dir.display()))
}

/// The hook reads the session's own name with `jq`. Without it the sync does
/// nothing at all rather than half of it, so this is worth saying out loud
/// wherever the plugin is installed.
pub fn jq_available() -> bool {
    std::process::Command::new("jq")
        .arg("--version")
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .status()
        .is_ok_and(|s| s.success())
}

#[cfg(unix)]
fn make_executable(path: &Path) -> Result<(), String> {
    use std::os::unix::fs::PermissionsExt;
    let mut perms = std::fs::metadata(path)
        .map_err(|e| format!("could not stat {}: {e}", path.display()))?
        .permissions();
    perms.set_mode(0o755);
    std::fs::set_permissions(path, perms)
        .map_err(|e| format!("could not make {} executable: {e}", path.display()))
}

#[cfg(not(unix))]
fn make_executable(_path: &Path) -> Result<(), String> {
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn install_then_status_then_uninstall() {
        let tmp = tempfile::tempdir().unwrap();
        let dir = tmp.path().join("skills").join(PLUGIN_NAME);

        assert_eq!(status_in(&dir), Status::NotInstalled);
        install_in(&dir, false).expect("a clean install");
        assert_eq!(status_in(&dir), Status::Installed);

        // Installing twice is not an error and not a change.
        install_in(&dir, false).expect("re-install over an identical copy");
        assert_eq!(status_in(&dir), Status::Installed);

        uninstall_in(&dir).expect("uninstall");
        assert!(!dir.exists());
        // Uninstalling what is not there is a no-op, not a failure.
        uninstall_in(&dir).expect("second uninstall");
    }

    #[test]
    fn an_older_install_is_outdated() {
        let tmp = tempfile::tempdir().unwrap();
        let dir = tmp.path().join(PLUGIN_NAME);
        install_in(&dir, false).unwrap();

        let manifest = dir.join(".claude-plugin/plugin.json");
        let old = std::fs::read_to_string(&manifest)
            .unwrap()
            .replace(SHIPPED_VERSION, "1");
        std::fs::write(&manifest, old).unwrap();

        match status_in(&dir) {
            Status::Outdated { installed } => assert_eq!(installed, "1"),
            other => panic!("expected Outdated, got {other:?}"),
        }
        install_in(&dir, false).expect("an upgrade installs without confirmation");
        assert_eq!(status_in(&dir), Status::Installed);
    }

    /// A branch build installed a newer plugin beside an older release. The
    /// release must not call that outdated — "upgrading" would downgrade —
    /// and must not nag about it at startup.
    #[test]
    fn a_newer_install_is_not_outdated() {
        let tmp = tempfile::tempdir().unwrap();
        let dir = tmp.path().join(PLUGIN_NAME);
        install_in(&dir, false).unwrap();
        let manifest = dir.join(".claude-plugin/plugin.json");
        let newer = std::fs::read_to_string(&manifest)
            .unwrap()
            .replace(&format!("\"{SHIPPED_VERSION}\""), "\"999\"");
        std::fs::write(&manifest, newer).unwrap();

        let status = status_in(&dir);
        assert_eq!(
            status,
            Status::Newer {
                installed: "999".into()
            }
        );
        assert_eq!(
            auto_action(&status, false, true, false, false),
            AutoAction::Nothing,
            "a newer build's install is left alone"
        );
        assert!(install_in(&dir, false).is_err(), "no silent downgrade");
        install_in(&dir, true).expect("an explicit re-install replaces it");
        assert_eq!(status_in(&dir), Status::Installed);
        assert!(is_newer("10", "9") && !is_newer("9", "10") && !is_newer("x", "1"));
    }

    /// The files are forestui's own: whatever happened to one, an install puts
    /// it back without asking.
    #[test]
    fn a_changed_or_missing_file_is_put_back() {
        let tmp = tempfile::tempdir().unwrap();
        let dir = tmp.path().join(PLUGIN_NAME);
        install_in(&dir, false).unwrap();

        let script = dir.join(EXECUTABLES[0]);
        for damage in [
            || Some("#!/bin/sh\n# something else\n"),
            || None::<&'static str>,
        ] {
            match damage() {
                Some(text) => std::fs::write(&script, text).unwrap(),
                None => std::fs::remove_file(&script).unwrap(),
            }
            assert_eq!(status_in(&dir), Status::Damaged);
            assert_eq!(
                auto_action(&Status::Damaged, false, true, false, false),
                AutoAction::Update
            );
            install_in(&dir, false).expect("no confirmation needed");
            assert_eq!(status_in(&dir), Status::Installed);
        }
    }

    /// A restart is mentioned only when it changes something: the scripts are
    /// read from disk at every event, the list of events is not.
    #[test]
    fn an_upgrade_mentions_a_restart_only_for_new_events() {
        let tmp = tempfile::tempdir().unwrap();
        let dir = tmp.path().join(PLUGIN_NAME);
        install_in(&dir, false).unwrap();
        let old = Status::Outdated {
            installed: "1".into(),
        };
        let message = || update_message(&old, needs_restart(&dir));

        std::fs::write(dir.join(EXECUTABLES[0]), "#!/bin/sh\n").unwrap();
        assert_eq!(
            message(),
            format!("Claude integration upgraded (to v{SHIPPED_VERSION})")
        );
        let hooks = dir.join(HOOKS);
        let same: serde_json::Value =
            serde_json::from_str(&std::fs::read_to_string(&hooks).unwrap()).unwrap();
        std::fs::write(&hooks, same.to_string()).unwrap();
        assert!(!needs_restart(&dir), "the same events, spelled differently");

        std::fs::write(&hooks, r#"{"hooks":{"Stop":[]}}"#).unwrap();
        assert_eq!(
            message(),
            format!(
                "Claude integration upgraded (to v{SHIPPED_VERSION}), \
                 restart running Claudes to get all of it"
            )
        );
        std::fs::remove_file(&hooks).unwrap();
        assert!(needs_restart(&dir));
        assert_eq!(
            update_message(&Status::Damaged, false),
            "Claude integration repaired"
        );
    }

    /// The whole automatic-install table (issue #76): install when missing
    /// unless opted out, update when outdated or damaged, leave current and
    /// newer installs alone — and never at all without Claude, or from a
    /// source build that was not opted in.
    #[test]
    fn the_automatic_install_follows_the_table() {
        use AutoAction::{Install, Nothing, Update};
        let outdated = Status::Outdated {
            installed: "3".into(),
        };
        let newer = Status::Newer {
            installed: "99".into(),
        };
        let release =
            |status: &Status, opted_out: bool| auto_action(status, opted_out, true, false, false);
        assert_eq!(release(&Status::NotInstalled, false), Install);
        assert_eq!(release(&Status::NotInstalled, true), Nothing, "opted out");
        assert_eq!(release(&outdated, false), Update);
        assert_eq!(release(&Status::Damaged, false), Update);
        assert_eq!(release(&Status::Installed, false), Nothing);
        assert_eq!(release(&newer, false), Nothing);

        // No Claude here: nothing to integrate with.
        assert_eq!(
            auto_action(&Status::NotInstalled, false, false, false, false),
            Nothing
        );
        // A source build leaves the real install alone…
        for status in [&Status::NotInstalled, &outdated, &Status::Damaged] {
            assert_eq!(auto_action(status, false, true, true, false), Nothing);
        }
        // …unless the sandbox opts it in.
        assert_eq!(
            auto_action(&Status::NotInstalled, false, true, true, true),
            Install
        );
        assert_eq!(auto_action(&outdated, false, true, true, true), Update);
    }

    /// And the real status of a freshly written old-version install is one
    /// the automatic install updates.
    #[test]
    fn an_old_install_reads_as_outdated_and_notifies() {
        let tmp = tempfile::tempdir().unwrap();
        let dir = tmp.path().join(PLUGIN_NAME);
        install_in(&dir, false).unwrap();
        std::fs::write(
            dir.join(".claude-plugin/plugin.json"),
            format!("{{\"name\":\"{PLUGIN_NAME}\",\"version\":\"3\"}}"),
        )
        .unwrap();

        let status = status_in(&dir);
        assert!(matches!(status, Status::Outdated { .. }), "{status:?}");
        assert_eq!(
            auto_action(&status, false, true, false, false),
            AutoAction::Update
        );
    }

    /// The opt-out is a file of its own: set by an uninstall, cleared by an
    /// install by hand, and a missing file is "not opted out".
    #[test]
    fn the_opt_out_is_a_file_of_its_own() {
        let tmp = tempfile::tempdir().unwrap();
        let path = tmp.path().join("forestui").join("claude-plugin-opted-out");
        set_opted_out_at(&path, false).expect("clearing nothing is fine");
        assert!(!path.exists());
        set_opted_out_at(&path, true).unwrap();
        assert!(path.exists());
        set_opted_out_at(&path, true).expect("setting twice is fine");
        set_opted_out_at(&path, false).unwrap();
        assert!(!path.exists());
    }

    /// A recursive delete guarded by a substring match would take
    /// "forestui-integration-fork" with it.
    #[test]
    fn uninstall_refuses_a_plugin_whose_name_merely_contains_ours() {
        let tmp = tempfile::tempdir().unwrap();
        let dir = tmp.path().join("forestui-integration-fork");
        std::fs::create_dir_all(dir.join(".claude-plugin")).unwrap();
        std::fs::write(
            dir.join(".claude-plugin/plugin.json"),
            "{\"name\":\"forestui-integration-fork\"}",
        )
        .unwrap();

        uninstall_in(&dir).expect_err("must refuse a different plugin");
        assert!(dir.exists());
    }

    #[test]
    fn uninstall_refuses_a_directory_it_does_not_own() {
        let tmp = tempfile::tempdir().unwrap();
        let dir = tmp.path().join("someone-elses-plugin");
        std::fs::create_dir_all(dir.join(".claude-plugin")).unwrap();
        std::fs::write(
            dir.join(".claude-plugin/plugin.json"),
            "{\"name\":\"something-else\"}",
        )
        .unwrap();

        uninstall_in(&dir).expect_err("must refuse");
        assert!(dir.exists());
    }

    /// The hook is run as a command by Claude; a non-executable file is a
    /// silent no-op that would look exactly like the feature not working.
    #[cfg(unix)]
    #[test]
    fn the_hook_script_is_installed_executable() {
        use std::os::unix::fs::PermissionsExt;
        let tmp = tempfile::tempdir().unwrap();
        let dir = tmp.path().join(PLUGIN_NAME);
        install_in(&dir, false).unwrap();

        for rel in EXECUTABLES {
            let mode = std::fs::metadata(dir.join(rel))
                .unwrap()
                .permissions()
                .mode();
            assert_eq!(mode & 0o111, 0o111, "{rel}: owner/group/other execute");
        }
    }
}
