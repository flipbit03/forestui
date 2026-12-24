//! Data models for forestui.
//!
//! [`Settings`] and [`AppStateData`] are what the two config files hold.
//! **Changing a saved shape means bumping the version, adding a migration and
//! adding a sample**: `services/config_file.rs` says how, and its tests fail
//! until it is done. Every field also has a default, so a file missing one
//! loads.

use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use uuid::Uuid;

pub const MAX_CLAUDE_COMMAND_LENGTH: usize = 200;
pub const MAX_BUTTON_LABEL_LENGTH: usize = 20;
pub const MAX_BUTTON_PREFIX_LENGTH: usize = 20;

/// Derive a tab tag from a button label.
///
/// Lowercase, keep `[a-z0-9_-]`, collapse other runs to `-`, strip leading and
/// trailing `-`, truncate to [`MAX_BUTTON_PREFIX_LENGTH`].
pub fn derive_prefix(label: &str) -> String {
    let lowered = label.to_lowercase();
    let mut out = String::with_capacity(lowered.len());
    let mut pending_dash = false;
    for ch in lowered.chars() {
        if ch.is_ascii_lowercase() || ch.is_ascii_digit() || ch == '_' || ch == '-' {
            if pending_dash {
                out.push('-');
                pending_dash = false;
            }
            out.push(ch);
        } else if !out.is_empty() {
            pending_dash = true;
        }
    }
    let trimmed = out.trim_matches('-');
    trimmed.chars().take(MAX_BUTTON_PREFIX_LENGTH).collect()
}

fn has_control_chars(s: &str) -> bool {
    s.chars().any(|c| matches!(c, '\n' | '\r' | '\t' | '\0'))
}

pub fn validate_button_label(label: &str) -> Option<String> {
    if label.is_empty() {
        return Some("Label cannot be empty".into());
    }
    if label.chars().count() > MAX_BUTTON_LABEL_LENGTH {
        return Some(format!(
            "Label too long (max {MAX_BUTTON_LABEL_LENGTH} characters)"
        ));
    }
    if has_control_chars(label) {
        return Some("Label cannot contain control characters".into());
    }
    None
}

pub fn validate_button_prefix(prefix: &str) -> Option<String> {
    if prefix.is_empty() {
        return Some("Tag cannot be empty".into());
    }
    if prefix.chars().count() > MAX_BUTTON_PREFIX_LENGTH {
        return Some(format!(
            "Tag too long (max {MAX_BUTTON_PREFIX_LENGTH} characters)"
        ));
    }
    let valid = prefix
        .chars()
        .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-' || c == '_');
    if !valid {
        return Some("Tag must be lowercase letters, digits, '-' or '_'".into());
    }
    None
}

/// Validate a custom Claude command. An empty command is valid here (it clears
/// the value); callers that require a command check for emptiness themselves.
pub fn validate_claude_command(command: &str) -> Option<String> {
    if command.is_empty() {
        return None;
    }
    if command.chars().count() > MAX_CLAUDE_COMMAND_LENGTH {
        return Some(format!(
            "Command too long (max {MAX_CLAUDE_COMMAND_LENGTH} characters)"
        ));
    }
    if has_control_chars(command) {
        return Some("Command cannot contain newlines or control characters".into());
    }
    None
}

/// A user-configured custom Claude command button.
///
/// `label` is shown on the button. `prefix` is the tab tag its windows carry
/// (`"yolodisc"` draws `yolodisc|<name>`). `command` runs as-is.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CustomClaudeButton {
    pub label: String,
    pub prefix: String,
    pub command: String,
}

impl CustomClaudeButton {
    /// Whether this button's command enables the permissions bypass.
    pub fn is_yolo_style(&self) -> bool {
        self.command.contains("--dangerously-skip-permissions")
    }
}

fn default_true() -> bool {
    true
}

fn now() -> DateTime<Utc> {
    Utc::now()
}

/// The longest workspace name the add modal accepts.
pub const MAX_WORKSPACE_NAME_LENGTH: usize = 40;

/// A plain folder tracked for running agents in — never treated as a git
/// repository. It has no worktrees, branch or issues; it is the Claude half of
/// forestui on any directory.
///
/// A separate type rather than a flag on [`Repository`] on purpose: every
/// function that takes a `Repository` assumes git, and none of them can be
/// handed a workspace by mistake.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Workspace {
    #[serde(default = "Uuid::new_v4")]
    pub id: Uuid,
    pub name: String,
    pub path: String,
}

impl Workspace {
    pub fn new(name: String, path: String) -> Self {
        Self {
            id: Uuid::new_v4(),
            name,
            path,
        }
    }
}

/// Why a workspace name is not acceptable, or `None` when it is. Uniqueness
/// against tracked names is the caller's job; this checks the text alone.
pub fn validate_workspace_name(name: &str) -> Option<String> {
    let trimmed = name.trim();
    if trimmed.is_empty() {
        return Some("Name cannot be empty".into());
    }
    if trimmed.chars().count() > MAX_WORKSPACE_NAME_LENGTH {
        return Some(format!(
            "Name too long (max {MAX_WORKSPACE_NAME_LENGTH} characters)"
        ));
    }
    if trimmed.chars().any(char::is_control) {
        return Some("Name cannot contain control characters".into());
    }
    // Window names are `<workspace>:<child>` and `<repo>:<worktree>`: a ':'
    // (or a '/') in the name would let a workspace impersonate one of those.
    if trimmed.contains([':', '/']) {
        return Some("Name cannot contain ':' or '/'".into());
    }
    // The name is also a folder: its repositories' worktrees go to
    // `<forest>/<name>/<repo>/` (issue #74 R8), and `.` or `..` would put
    // them in the forest itself or outside it.
    if trimmed == "." || trimmed == ".." {
        return Some("Name cannot be '.' or '..'".into());
    }
    None
}

/// Represents a Git worktree.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Worktree {
    #[serde(default = "Uuid::new_v4")]
    pub id: Uuid,
    pub name: String,
    pub branch: String,
    pub path: String,
    #[serde(default)]
    pub is_archived: bool,
    #[serde(default)]
    pub sort_order: Option<i64>,
    #[serde(default = "now")]
    pub last_modified: DateTime<Utc>,
    /// Branch this worktree was created from (e.g. `origin/main`).
    #[serde(default)]
    pub base_branch: Option<String>,
    /// Git commit ref at the time the worktree was created.
    #[serde(default)]
    pub created_from_ref: Option<String>,
}

impl Worktree {
    pub fn new(name: String, branch: String, path: String) -> Self {
        Self {
            id: Uuid::new_v4(),
            name,
            branch,
            path,
            is_archived: false,
            sort_order: None,
            last_modified: Utc::now(),
            base_branch: None,
            created_from_ref: None,
        }
    }
}

/// Represents a Git repository with its worktrees.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Repository {
    #[serde(default = "Uuid::new_v4")]
    pub id: Uuid,
    pub name: String,
    pub source_path: String,
    #[serde(default)]
    pub worktrees: Vec<Worktree>,
}

impl Repository {
    pub fn new(name: String, source_path: String) -> Self {
        Self {
            id: Uuid::new_v4(),
            name,
            source_path,
            worktrees: Vec::new(),
        }
    }

    /// Active (non-archived) worktrees sorted by explicit order, then recency.
    pub fn active_worktrees(&self) -> Vec<&Worktree> {
        let mut active: Vec<&Worktree> = self.worktrees.iter().filter(|w| !w.is_archived).collect();
        active.sort_by(|a, b| {
            let ao = a.sort_order.unwrap_or(i64::MAX);
            let bo = b.sort_order.unwrap_or(i64::MAX);
            ao.cmp(&bo)
                .then_with(|| b.last_modified.cmp(&a.last_modified))
        });
        active
    }

    /// Archived worktrees sorted by recency.
    pub fn archived_worktrees(&self) -> Vec<&Worktree> {
        let mut archived: Vec<&Worktree> =
            self.worktrees.iter().filter(|w| w.is_archived).collect();
        archived.sort_by_key(|w| std::cmp::Reverse(w.last_modified));
        archived
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Speaker {
    User,
    Claude,
}

impl Speaker {
    pub fn label(self) -> &'static str {
        match self {
            Speaker::User => "user:",
            Speaker::Claude => "claude:",
        }
    }
}

/// One side speaking, for the preview on a session card.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SessionTurn {
    pub speaker: Speaker,
    pub text: String,
}

/// A Claude Code session discovered on disk.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ClaudeSession {
    pub id: String,
    /// What to show in the list: the name Claude records, else the first prompt.
    pub title: String,
    /// A name a human chose via `/rename`, if any. Only this is eligible to
    /// seed a tmux window name — an ai-title is a sentence and the first-prompt
    /// fallback is 100 characters of prose; neither is a tab name.
    pub custom_title: Option<String>,
    /// The last two turns, oldest first. What identifies a conversation is the
    /// exchange it stopped on, not either half alone.
    pub recent_turns: Vec<SessionTurn>,
    pub last_timestamp: DateTime<Utc>,
    pub message_count: usize,
    /// The branch the conversation last saw (`gitBranch` on its records).
    /// Recognition data: a conversation is remembered by where it happened.
    pub git_branch: Option<String>,
    /// Token totals summed over every assistant record's `usage`. Kept as the
    /// API's own four categories because they are priced differently; the
    /// display and the cost estimate both derive from these.
    pub tokens: TokenUsage,
    /// The model of the last assistant record, for the cost estimate.
    pub model: Option<String>,
    /// The directory the session was recorded in. Two directories can share a
    /// Claude project folder (`my_infra`, `my-infra`), and this is how their
    /// transcripts are told apart.
    pub cwd: Option<String>,
}

/// Token counts as the API reports them, summed across a transcript.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct TokenUsage {
    pub input: u64,
    pub cache_write: u64,
    pub cache_read: u64,
    pub output: u64,
}

impl TokenUsage {
    /// Everything the model read, whatever the price tier.
    pub fn total_in(&self) -> u64 {
        self.input + self.cache_write + self.cache_read
    }

    pub fn is_zero(&self) -> bool {
        self.total_in() == 0 && self.output == 0
    }
}

impl ClaudeSession {
    pub fn relative_time(&self) -> String {
        crate::util::naturaltime(self.last_timestamp)
    }
}

fn default_editor() -> String {
    "vim".into()
}

fn default_branch_prefix() -> String {
    "feat/".into()
}

fn default_theme_name() -> String {
    "forest-dark".into()
}

/// Application settings, persisted to `~/.config/forestui/settings.json`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Settings {
    #[serde(default = "default_editor")]
    pub default_editor: String,
    #[serde(default = "default_branch_prefix")]
    pub branch_prefix: String,
    /// Slug of the named theme (`theme::THEMES`). Unknown slugs resolve to
    /// the default at activation.
    ///
    /// Not `theme`: files written before the theme picker carry an inert
    /// `"theme": "system"`, which is ignored on load and dropped on the next
    /// save. Reading that key for the palette is what once reset every launch
    /// to the default theme.
    #[serde(default = "default_theme_name")]
    pub theme_name: String,
    #[serde(default)]
    pub custom_buttons: Vec<CustomClaudeButton>,
    /// Start every Claude session forestui opens with `--remote-control`, so
    /// it can be picked up from the phone without remembering to `/rc` first.
    ///
    /// On by default, and a file without the key loads with it *on*: an
    /// existing install picks it up on update without anyone opening
    /// Settings. Only an explicit `false` — the user unticking it — turns it
    /// off.
    #[serde(default = "default_true")]
    pub remote_control: bool,
    /// Slug of the spinner style for working agents
    /// (`agent_status::SPINNERS`). Unknown slugs fall back to the default.
    #[serde(default = "default_agent_spinner")]
    pub agent_spinner: String,
    /// How long each spinner frame stays up, in milliseconds. Snapped to the
    /// nearest speed Settings offers.
    #[serde(default = "default_agent_spinner_ms")]
    pub agent_spinner_ms: u64,
    /// Show agent activity as a progress ring/bar in the outer terminal's tab
    /// (OSC 9;4). `None` is "auto": on for terminals known to draw it
    /// (Windows Terminal, Ghostty, ConEmu), off elsewhere — a terminal that
    /// does not know 9;4 may show it as a notification.
    #[serde(default)]
    pub agent_terminal_progress: Option<bool>,
    /// Show the machine's short hostname after the forest in the outer
    /// terminal title. On by default, and a file without the key loads with
    /// it on, as `remote_control` does.
    #[serde(default = "default_true")]
    pub title_hostname: bool,
    /// Draw the tab tag (the launcher a window was opened with) dimmed.
    #[serde(default = "default_true", deserialize_with = "lenient_tab_tag_dim")]
    pub tab_tag_dim: bool,
    /// Where a tagged tab draws its agent icon: `start`, `middle` (in the
    /// separator's slot, so the tab never changes width) or `end`.
    ///
    /// The four tab settings are strings checked on load, not serde enums:
    /// an unknown variant would fail the whole file, and a value this build
    /// does not like must cost only itself.
    #[serde(
        default = "default_tab_icon_position",
        deserialize_with = "lenient_tab_icon_position"
    )]
    pub tab_icon_position: String,
    /// The one-column character between a tab's tag and its name.
    #[serde(
        default = "default_tab_separator",
        deserialize_with = "lenient_tab_separator"
    )]
    pub tab_separator: String,
    /// The separator's tmux colour on inactive tabs; empty draws it in the
    /// tab's own colour.
    #[serde(
        default = "default_tab_separator_colour",
        deserialize_with = "lenient_tab_separator_colour"
    )]
    pub tab_separator_colour: String,
    /// The sidebar's width in columns, set by dragging the divider (issue
    /// #74 R12). Clamped where it is drawn, never here: a narrow terminal
    /// draws it narrower without forgetting the chosen width.
    #[serde(default = "default_sidebar_width")]
    pub sidebar_width: u16,
}

/// The sidebar's width before anyone drags the divider, and what a
/// double-click on it goes back to.
pub const DEFAULT_SIDEBAR_WIDTH: u16 = 35;

impl Settings {
    /// These settings with one change made to them: each setting that differs
    /// between `from` and `to` as it is in `to`, and the rest left alone.
    pub fn with_change(&self, from: &Self, to: &Self) -> Self {
        let keys = |settings: &Self| match serde_json::to_value(settings) {
            Ok(serde_json::Value::Object(keys)) => keys,
            _ => serde_json::Map::new(),
        };
        let (mut now, from) = (keys(self), keys(from));
        for (key, value) in keys(to) {
            if from.get(&key) != Some(&value) {
                now.insert(key, value);
            }
        }
        serde_json::from_value(now.into()).unwrap_or_else(|_| to.clone())
    }
}

fn default_sidebar_width() -> u16 {
    DEFAULT_SIDEBAR_WIDTH
}

fn default_tab_icon_position() -> String {
    crate::tab_look::IconPosition::default().slug().into()
}

fn default_tab_separator() -> String {
    crate::tab_look::DEFAULT_SEPARATOR.into()
}

fn default_tab_separator_colour() -> String {
    crate::tab_look::DEFAULT_SEPARATOR_COLOUR.into()
}

/// Any JSON value, so a wrong type is a value to fall back from rather than
/// an error that fails the whole settings file.
fn any_value<'de, D: serde::Deserializer<'de>>(
    deserializer: D,
) -> Result<serde_json::Value, D::Error> {
    serde_json::Value::deserialize(deserializer)
}

fn lenient_tab_tag_dim<'de, D: serde::Deserializer<'de>>(
    deserializer: D,
) -> Result<bool, D::Error> {
    Ok(any_value(deserializer)?.as_bool().unwrap_or(true))
}

/// A string setting that `valid` accepts, or its default.
fn lenient_string<'de, D: serde::Deserializer<'de>>(
    deserializer: D,
    valid: impl Fn(&str) -> bool,
    default: fn() -> String,
) -> Result<String, D::Error> {
    Ok(any_value(deserializer)?
        .as_str()
        .filter(|value| valid(value))
        .map_or_else(default, String::from))
}

fn lenient_tab_icon_position<'de, D: serde::Deserializer<'de>>(
    deserializer: D,
) -> Result<String, D::Error> {
    lenient_string(
        deserializer,
        |v| crate::tab_look::IconPosition::from_slug(v).is_some(),
        default_tab_icon_position,
    )
}

fn lenient_tab_separator<'de, D: serde::Deserializer<'de>>(
    deserializer: D,
) -> Result<String, D::Error> {
    lenient_string(
        deserializer,
        |v| crate::tab_look::separator_error(v).is_none(),
        default_tab_separator,
    )
}

fn lenient_tab_separator_colour<'de, D: serde::Deserializer<'de>>(
    deserializer: D,
) -> Result<String, D::Error> {
    lenient_string(
        deserializer,
        |v| crate::tab_look::colour_error(v).is_none(),
        default_tab_separator_colour,
    )
}

fn default_agent_spinner() -> String {
    crate::agent_status::DEFAULT_SPINNER.into()
}

fn default_agent_spinner_ms() -> u64 {
    crate::agent_status::DEFAULT_SPEED_MS
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            default_editor: default_editor(),
            branch_prefix: default_branch_prefix(),
            theme_name: default_theme_name(),
            custom_buttons: Vec::new(),
            remote_control: true,
            agent_spinner: default_agent_spinner(),
            agent_spinner_ms: default_agent_spinner_ms(),
            agent_terminal_progress: None,
            title_hostname: true,
            tab_tag_dim: true,
            tab_icon_position: default_tab_icon_position(),
            tab_separator: default_tab_separator(),
            tab_separator_colour: default_tab_separator_colour(),
            sidebar_width: DEFAULT_SIDEBAR_WIDTH,
        }
    }
}

/// The current sidebar selection.
///
/// Not persisted, so its shape is free to change: a launch always starts with
/// nothing selected.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum Selection {
    #[default]
    None,
    Repository(Uuid),
    Worktree {
        repo: Uuid,
        worktree: Uuid,
    },
    Workspace(Uuid),
}

impl Selection {
    pub fn is_repository(&self) -> bool {
        matches!(self, Selection::Repository(_))
    }

    pub fn is_worktree(&self) -> bool {
        matches!(self, Selection::Worktree { .. })
    }

    pub fn is_workspace(&self) -> bool {
        matches!(self, Selection::Workspace(_))
    }

    /// The repository a repository or worktree selection belongs to.
    pub fn repository_id(&self) -> Option<Uuid> {
        match *self {
            Selection::Repository(repo) | Selection::Worktree { repo, .. } => Some(repo),
            _ => None,
        }
    }

    pub fn worktree_id(&self) -> Option<Uuid> {
        match *self {
            Selection::Worktree { worktree, .. } => Some(worktree),
            _ => None,
        }
    }

    pub fn workspace_id(&self) -> Option<Uuid> {
        match *self {
            Selection::Workspace(id) => Some(id),
            _ => None,
        }
    }

    /// What kind of thing is selected — the footer shows the keys that apply
    /// to it.
    pub fn kind(&self) -> SelectionKind {
        match self {
            Selection::None => SelectionKind::None,
            Selection::Repository(_) => SelectionKind::Repository,
            Selection::Worktree { .. } => SelectionKind::Worktree,
            Selection::Workspace(_) => SelectionKind::Workspace,
        }
    }
}

/// [`Selection`] without its ids.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SelectionKind {
    None,
    Repository,
    /// A repository inside a workspace (issue #74 R5): a full repository
    /// that cannot be removed on its own.
    WorkspaceRepository,
    Worktree,
    Workspace,
}

#[derive(Debug, Clone, Deserialize)]
pub struct GitHubLabel {
    pub name: String,
}

/// A GitHub issue as returned by `gh issue list --json ...`.
///
/// Only the fields the UI shows are modelled; serde ignores the rest of the
/// payload, so the `--json` request stays unchanged.
#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct GitHubIssue {
    #[serde(default)]
    pub number: i64,
    #[serde(default)]
    pub title: String,
    pub created_at: DateTime<Utc>,
    pub updated_at: DateTime<Utc>,
    #[serde(default)]
    pub labels: Vec<GitHubLabel>,
}

impl GitHubIssue {
    /// Branch-safe name derived from the issue, e.g. `42-fix-login-bug`.
    pub fn branch_name(&self) -> String {
        let lowered = self.title.to_lowercase();
        let mut slug = String::with_capacity(lowered.len());
        let mut pending_dash = false;
        for ch in lowered.chars() {
            if ch.is_ascii_lowercase() || ch.is_ascii_digit() {
                if pending_dash && !slug.is_empty() {
                    slug.push('-');
                }
                pending_dash = false;
                slug.push(ch);
            } else {
                pending_dash = true;
            }
        }
        if pending_dash && !slug.is_empty() {
            slug.push('-');
        }
        let truncated: String = slug.chars().take(40).collect();
        format!("{}-{}", self.number, truncated.trim_matches('-'))
    }

    pub fn relative_time(&self) -> String {
        crate::util::naturaltime(self.updated_at)
    }
}

/// Serializable form of the per-forest state file.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct AppStateData {
    #[serde(default)]
    pub repositories: Vec<Repository>,
    /// Pinned Claude sessions, keyed by the path whose pane shows them (a
    /// worktree's path or a repository's source path) — session ids in pin
    /// order, which is the order they are shown in.
    #[serde(default)]
    pub pinned_sessions: std::collections::HashMap<String, Vec<String>>,
    /// Plain folders tracked as workspaces. The release before this one
    /// ignores the key and drops it on its next save — accepted (issue #74
    /// D4): it is a list of paths that takes seconds to re-add.
    #[serde(default)]
    pub workspaces: Vec<Workspace>,
}

/// Severity of a transient notification.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Severity {
    Information,
    Warning,
    Error,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn derive_prefix_slugifies() {
        assert_eq!(derive_prefix("YoloDisc"), "yolodisc");
        assert_eq!(derive_prefix("New Session: Opus"), "new-session-opus");
        assert_eq!(derive_prefix("--weird--"), "weird");
        assert_eq!(derive_prefix(""), "");
        assert_eq!(derive_prefix("a".repeat(40).as_str()).len(), 20);
    }

    #[test]
    fn button_labels_and_prefixes_are_validated() {
        assert!(validate_button_label("").is_some());
        assert!(validate_button_label(&"x".repeat(21)).is_some());
        assert!(validate_button_label("ok\nno").is_some());
        assert!(validate_button_label("fine").is_none());

        assert!(validate_button_prefix("Bad").is_some());
        assert!(validate_button_prefix("good-1_2").is_none());

        assert!(validate_claude_command("").is_none());
        assert!(validate_claude_command(&"x".repeat(201)).is_some());
        assert!(validate_claude_command("claude --model opus").is_none());
    }

    #[test]
    fn yolo_style_detection() {
        let b = CustomClaudeButton {
            label: "x".into(),
            prefix: "x".into(),
            command: "claude --dangerously-skip-permissions".into(),
        };
        assert!(b.is_yolo_style());
    }

    /// A file from the release before the tab settings loads them at their
    /// defaults; a file with bad tab values loads everything else and the
    /// defaults for just those; good values round-trip.
    #[test]
    fn tab_settings_load_leniently() {
        let old: Settings =
            serde_json::from_str(r#"{"default_editor": "nvim", "title_hostname": false}"#).unwrap();
        assert_eq!(old.default_editor, "nvim");
        assert!(old.tab_tag_dim);
        assert_eq!(old.tab_icon_position, "middle");
        assert_eq!(old.tab_separator, "|");
        assert_eq!(old.tab_separator_colour, "colour75");

        for (position, separator, colour) in [
            ("diagonal", "ab", "colour256"),
            ("diagonal", "😀", "#12345"),
            ("diagonal", "#", "red"),
        ] {
            let json = format!(
                r#"{{"default_editor": "hx", "tab_icon_position": "{position}",
                    "tab_separator": "{separator}", "tab_separator_colour": "{colour}",
                    "tab_tag_dim": "yes"}}"#
            );
            let bad: Settings = serde_json::from_str(&json).unwrap();
            assert_eq!(bad.default_editor, "hx", "the rest of the file loads");
            assert_eq!(bad.tab_icon_position, "middle");
            assert_eq!(bad.tab_separator, "|");
            assert_eq!(bad.tab_separator_colour, "colour75");
            assert!(bad.tab_tag_dim);
        }
        let wrong_types: Settings = serde_json::from_str(
            r#"{"tab_icon_position": 3, "tab_separator": null, "tab_separator_colour": []}"#,
        )
        .unwrap();
        assert_eq!(wrong_types.tab_icon_position, "middle");
        assert_eq!(wrong_types.tab_separator, "|");

        let chosen = Settings {
            tab_tag_dim: false,
            tab_icon_position: "end".into(),
            tab_separator: " ".into(),
            tab_separator_colour: String::new(),
            ..Settings::default()
        };
        let back: Settings =
            serde_json::from_str(&serde_json::to_string(&chosen).unwrap()).unwrap();
        assert!(!back.tab_tag_dim);
        assert_eq!(back.tab_icon_position, "end");
        assert_eq!(back.tab_separator, " ");
        assert_eq!(back.tab_separator_colour, "");
    }

    #[test]
    fn issue_branch_name() {
        let issue: GitHubIssue = serde_json::from_str(
            r#"{"number":42,"title":"Fix login bug!","state":"OPEN","url":"u",
                "createdAt":"2026-01-01T00:00:00Z","updatedAt":"2026-01-01T00:00:00Z",
                "author":{"login":"me"},"assignees":[],"labels":[]}"#,
        )
        .unwrap();
        assert_eq!(issue.branch_name(), "42-fix-login-bug");
    }

    #[test]
    fn active_worktrees_sorted_by_order_then_recency() {
        let mut repo = Repository::new("r".into(), "/tmp/r".into());
        let mut a = Worktree::new("a".into(), "b".into(), "/tmp/a".into());
        a.sort_order = Some(1);
        let mut b = Worktree::new("b".into(), "b".into(), "/tmp/b".into());
        b.sort_order = Some(0);
        let mut c = Worktree::new("c".into(), "b".into(), "/tmp/c".into());
        c.is_archived = true;
        repo.worktrees = vec![a, b, c];
        let names: Vec<&str> = repo
            .active_worktrees()
            .iter()
            .map(|w| w.name.as_str())
            .collect();
        assert_eq!(names, vec!["b", "a"]);
        assert_eq!(repo.archived_worktrees().len(), 1);
    }

    #[test]
    fn state_roundtrips_its_json_shape() {
        let json = r#"{
          "repositories": [
            {"id": "0f2f2b7e-4d9c-4a1f-9f1a-1f2a3b4c5d6e", "name": "demo",
             "source_path": "/tmp/demo", "worktrees": [
               {"id": "1f2f2b7e-4d9c-4a1f-9f1a-1f2a3b4c5d6e", "name": "wt",
                "branch": "feat/x", "path": "/tmp/forest/demo/wt",
                "is_archived": false, "sort_order": null,
                "last_modified": "2026-08-14T18:37:28.123456Z",
                "base_branch": "origin/main", "created_from_ref": "abc1234"}]}]}"#;
        let state: AppStateData = serde_json::from_str(json).unwrap();
        assert_eq!(state.repositories.len(), 1);
        assert_eq!(state.repositories[0].worktrees[0].branch, "feat/x");
        let out = serde_json::to_string(&state).unwrap();
        assert!(out.contains("\"base_branch\":\"origin/main\""));
    }
}
