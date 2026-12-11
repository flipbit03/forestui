//! tmux integration.
//!
//! Every call travels over forestui's one control-mode connection (see
//! [`crate::services::tmux_control`]) and blocks for its reply — a few
//! milliseconds, with no process started per call. Only the bootstrap in
//! `cli.rs`, which runs before any session exists, starts `tmux` itself.

use std::path::{Path, PathBuf};

use crate::services::tmux_status as ts;
pub use crate::services::tmux_status::WindowKind;

pub const TUI_EDITORS: [&str; 10] = [
    "vim", "nvim", "vi", "emacs", "nano", "helix", "hx", "micro", "kakoune", "kak",
];

/// Are we running inside a tmux session?
pub fn is_inside_tmux() -> bool {
    std::env::var("TMUX").is_ok_and(|v| !v.is_empty())
}

/// Is this editor a TUI editor that should be opened in a tmux window?
pub fn is_tui_editor(editor: &str) -> bool {
    let base = editor.split_whitespace().next().unwrap_or("");
    TUI_EDITORS.contains(&base)
}

fn tmux(args: &[&str]) -> Option<String> {
    // Unit tests must never reach a real tmux server — the developer working
    // on forestui is, almost by definition, running forestui, and the test
    // binary inherits their `TMUX_PANE`. One test whose action path reached
    // `new-window` opened a real window in a real session; this gate makes
    // that whole class impossible instead of relying on every future test to
    // stay away from the launch paths. Under the gate tmux reads and writes
    // both answer as they do outside tmux entirely. (The control connection
    // carries the same gate, so this one is belt and braces.)
    if cfg!(test) {
        return None;
    }
    crate::services::tmux_control::run(args)
}

/// The tmux session forestui creates its windows in.
///
/// Resolved from `TMUX_PANE`, which names this process's own pane and so is
/// exact. This used to ask `list-clients` for the most recently active client
/// on the server, filtered by session group — but a session `ensure_tmux`
/// creates on first launch is not in a group at all (the grouped session is
/// only made when the base session already existed), so `session_group` came
/// back empty, the filter went inert, and the scan returned whichever session
/// the user had touched last. A second forestui, opened on a different forest,
/// therefore created its windows in the first one's session.
///
/// Sessions in a group genuinely share their windows, so there any member is a
/// correct target; the activity scan still runs in that case, so the window
/// opens in whichever terminal the user is actually looking at.
///
/// There is deliberately no fallback for a missing `TMUX_PANE`. The previous
/// implementation ended in "first attached session, else any session", and
/// guessing is what put windows in the wrong forestui: a caller that cannot
/// identify its own pane cannot identify its own session either, and failing
/// the action visibly beats acting on somebody else's session.
pub fn current_session() -> Option<String> {
    if !is_inside_tmux() {
        return None;
    }

    let pane = std::env::var("TMUX_PANE").ok()?;
    let own = tmux(&["display-message", "-p", "-t", &pane, "#{session_id}"])?
        .trim()
        .to_string();
    if own.is_empty() {
        return None;
    }

    let group = tmux(&["display-message", "-p", "-t", &pane, "#{session_group}"])
        .map(|s| s.trim().to_string())
        .unwrap_or_default();
    if group.is_empty() {
        return Some(own);
    }

    let clients = tmux(&[
        "list-clients",
        "-F",
        // forestui's own control connection is not a terminal anyone is
        // looking at; its line comes out empty and the parse skips it.
        // Counting it would make forestui's own commands the "most recent
        // activity" and pin every new window to the session the connection
        // happens to be attached to. Other control clients (iTerm2's
        // `tmux -CC`) are real terminals and count.
        // Any forestui's connection — its own or another forest's — attaches
        // with `no-output`; iTerm2's `-CC` does not.
        &format!(
            "#{{?#{{||:#{{==:#{{client_pid}},{}}},#{{m:*no-output*,#{{client_flags}}}}}},,#{{client_activity}} #{{session_id}} #{{session_group}}}}",
            crate::services::tmux_control::own_client_pid()
        ),
    ])
    .unwrap_or_default();
    Some(most_active_in_group(&clients, &group, &own))
}

/// Of the clients attached to our own session group, the session of the most
/// recently active one — falling back to our own session. Pure, for testing.
fn most_active_in_group(clients: &str, group: &str, own: &str) -> String {
    let mut best = own.to_string();
    let mut best_activity = i64::MIN;
    for line in clients.lines() {
        let parts: Vec<&str> = line.trim().splitn(3, ' ').collect();
        if parts.len() != 3 || parts[2] != group {
            continue;
        }
        let Ok(activity) = parts[0].parse::<i64>() else {
            continue;
        };
        if activity > best_activity {
            best_activity = activity;
            best = parts[1].to_string();
        }
    }
    best
}

/// The tmux window this process is running in.
///
/// Resolved from `TMUX_PANE` rather than the session's active window, which may
/// be a different window while forestui is starting up in the background.
pub fn current_window() -> Option<String> {
    if !is_inside_tmux() {
        return None;
    }
    let pane = std::env::var("TMUX_PANE").ok()?;
    tmux(&["display-message", "-p", "-t", &pane, "#{window_id}"]).map(|s| s.trim().to_string())
}

/// Rename the window forestui itself runs in, and make it plainly forestui's.
///
/// forestui may have been started in a window it opened earlier — a terminal
/// tab, or a Claude window whose session exited — which still carries that
/// window's kind, tag and path. Left there, the tab would read as a terminal,
/// and a relaunch from outside tmux, which knows forestui's window by its name
/// *and* its missing kind, would start a second forestui beside this one.
///
/// The Claude stamps stay: another pane of this window may still hold a live
/// Claude session, and they are what tracks it. And a second forestui started
/// in a tab the first one tracks takes that tab over in tmux while the first
/// still remembers it — the cost is at most an editor window not found again,
/// for a tab nobody edits in once forestui runs there.
pub fn rename_window(name: &str) -> bool {
    let Some(window) = current_window() else {
        return false;
    };
    for option in [ts::KIND, ts::TAG, ts::PATH] {
        tmux(&["set-option", "-wu", "-t", &window, option]);
    }
    tmux(&["rename-window", "-t", &window, name]).is_some()
}

/// Rename an arbitrary window by id.
///
/// This is how a *live* session is renamed: the title-sync plugin sees the tab
/// move and adopts the new name into the session on its next hook, exactly as
/// if the user had renamed the tab by hand. Nothing touches the transcript —
/// Claude holds it open, and the plugin path is the one that already works.
pub fn rename_window_by_id(window_id: &str, name: &str) -> bool {
    tmux(&["rename-window", "-t", window_id, name]).is_some()
}

/// Jump to a window, for the duplicate-open guard's "switch there" choice.
///
/// Qualified with the session the user is looking at. A bare window id
/// resolves against the *calling client's* session, and the caller is now
/// the control connection — in a grouped setup that is whichever group
/// member it attached to, not necessarily the terminal in front of the user.
pub fn select_window(window_id: &str) -> bool {
    let target = match current_session() {
        Some(session) => format!("{session}:{window_id}"),
        None => window_id.to_string(),
    };
    tmux(&["select-window", "-t", &target]).is_some()
}

/// The window holding a pane, and the tmux session that owns it.
///
/// This is how a heartbeat's recorded `TMUX_PANE` resolves back to something
/// forestui can offer to switch to — but only when the pane's session is
/// forestui's own, which is why the session rides along for the caller to
/// compare.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PaneWindow {
    pub tmux_session: String,
    pub window_id: String,
    pub window_name: String,
}

pub fn pane_window(pane: &str) -> Option<PaneWindow> {
    let out = tmux(&[
        "display-message",
        "-p",
        "-t",
        pane,
        "#{session_id}\t#{window_id}\t#{window_name}",
    ])?;
    let line = out.trim_end_matches('\n');
    let mut parts = line.splitn(3, '\t');
    Some(PaneWindow {
        tmux_session: parts.next()?.to_string(),
        window_id: parts.next()?.to_string(),
        // tmux prints a `$` in a name back as `\$`.
        window_name: crate::services::tmux_control::unescape_option(parts.next()?),
    })
}

/// What `ensure_focus_events` found, and therefore what exit has to undo.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FocusEvents {
    /// Not inside tmux, or tmux refused the option.
    Unavailable,
    /// Someone else's setting — leave it exactly as it is.
    AlreadyOn,
    /// Ours to undo, either because we just turned it on or because a previous
    /// forestui did and died before it could.
    Ours,
}

/// Marks `focus-events` as forestui's doing, so the option can be handed back
/// even when the run that set it never reached its cleanup.
///
/// Without it, one panic or `SIGTERM` would leave the option on forever: every
/// later run would find it already on, conclude it was the user's, and refuse
/// to touch it. A tmux user option is the natural place for the flag — it
/// lives exactly as long as the server whose setting it describes.
const FOCUS_EVENTS_MARKER: &str = "@forestui_focus_events";

/// Enable the tmux `focus-events` option so the app can refresh on focus.
///
/// It is a **server** option: turning it on reaches every session, window and
/// client on that tmux server, and nothing turns it off again on its own. That
/// is not free — while it is on, tmux asks the terminal for focus reporting,
/// and a focus report that arrives between the prefix key and the next key
/// cancels the tmux command (issue #51). So this reports whether the option is
/// ours to undo, and [`disable_focus_events`] hands it back.
pub fn ensure_focus_events() -> FocusEvents {
    if !is_inside_tmux() {
        return FocusEvents::Unavailable;
    }

    if tmux(&["show-options", "-gv", "focus-events"]).is_some_and(|v| v.trim() == "on") {
        return if marked_as_ours() {
            FocusEvents::Ours
        } else {
            FocusEvents::AlreadyOn
        };
    }

    if tmux(&["set-option", "-g", "focus-events", "on"]).is_some() {
        let _ = tmux(&["set-option", "-g", FOCUS_EVENTS_MARKER, "on"]);
        FocusEvents::Ours
    } else {
        FocusEvents::Unavailable
    }
}

/// Put `focus-events` back to off, for the run that owns it.
///
/// Only called for [`FocusEvents::Ours`], so a user who set the option
/// themselves keeps it. Two forestui instances can still disagree — the first
/// to exit turns it off under the second, which costs that instance its
/// refresh-on-return until it restarts. That is the cheaper of the two
/// mistakes: the other one is changing the user's server permanently and never
/// telling them.
pub fn disable_focus_events() {
    if !is_inside_tmux() {
        return;
    }
    let _ = tmux(&["set-option", "-g", "focus-events", "off"]);
    let _ = tmux(&["set-option", "-gu", FOCUS_EVENTS_MARKER]);
}

/// Hand back a `focus-events` a previous forestui stranded, for a run that
/// wants nothing to do with it.
///
/// `--no-focus-events` is what someone reaches for when focus reporting is
/// costing them a tmux prefix, so it has to clear the setting a crashed run
/// left behind rather than only declining to add one.
pub fn release_stranded_focus_events() {
    if is_inside_tmux() && marked_as_ours() {
        disable_focus_events();
    }
}

/// Whether a forestui — this one or one that died before cleaning up — is what
/// turned `focus-events` on.
fn marked_as_ours() -> bool {
    // An unset user option is an error, not an empty value, so a failed call
    // is the "not ours" answer rather than something to report.
    tmux(&["show-options", "-gv", FOCUS_EVENTS_MARKER]).is_some_and(|v| v.trim() == "on")
}

/// Every window of the current session, one line each:
/// `id \t kind \t path \t session \t name`. The name goes last because it
/// is the one field that can hold a tab (a session title is not the user's
/// own text).
fn window_listing() -> String {
    let Some(session) = current_session() else {
        return String::new();
    };
    let format = format!(
        "#{{window_id}}\t#{{{}}}\t#{{{}}}\t#{{@claude_session_id}}\t#{{window_name}}",
        ts::KIND,
        ts::PATH
    );
    tmux(&["list-windows", "-t", &session, "-F", &format]).unwrap_or_default()
}

/// One line of [`window_listing`], unescaped: tmux prints a `$` in an option
/// value or a window name back as `\$` (checked on tmux 3.4), so a path or
/// name holding one would otherwise never equal the string forestui wrote.
struct ListedWindow {
    id: String,
    kind: String,
    path: String,
    session: String,
    name: String,
}

impl ListedWindow {
    /// The kind a window counts as. A window with no kind of its own but a
    /// Claude session stamped on it — the previous release opened it — is a
    /// Claude window, so a resumed session cannot take its name.
    fn kind(&self) -> &str {
        if self.kind.is_empty() && !self.session.is_empty() {
            WindowKind::Claude.as_str()
        } else {
            &self.kind
        }
    }
}

fn parse_listing(out: &str) -> impl Iterator<Item = ListedWindow> + '_ {
    use crate::services::tmux_control::unescape_option as unescape;
    out.lines().filter_map(|line| {
        let mut parts = line.splitn(5, '\t');
        Some(ListedWindow {
            id: parts.next()?.to_string(),
            kind: unescape(parts.next()?),
            path: unescape(parts.next()?),
            session: parts.next()?.to_string(),
            name: unescape(parts.next()?),
        })
    })
}

/// The names of the windows of one kind, from a [`window_listing`].
fn same_kind_names(out: &str, kind: WindowKind) -> Vec<String> {
    parse_listing(out)
        .filter(|w| w.kind() == kind.as_str())
        .map(|w| w.name)
        .collect()
}

/// An editor window already open for a worktree.
#[derive(Debug, Clone, PartialEq, Eq)]
enum FoundEditor {
    /// Stamped by forestui as that path's editor.
    Stamped(String),
    /// The previous release's, found by its exact old name and carrying no
    /// stamps yet.
    Legacy(String),
}

/// The editor window already open for `path`, from a [`window_listing`]: the
/// one forestui stamped as the editor for that path — whatever its tab is
/// called now — or else one the previous release opened, which carries no
/// stamps and is found by its exact old name `edit:<worktree>`.
fn find_editor(out: &str, path: &str, worktree_name: &str) -> Option<FoundEditor> {
    let legacy = format!("edit:{worktree_name}");
    let mut fallback = None;
    for window in parse_listing(out) {
        if window.kind == WindowKind::Edit.as_str() && window.path == path {
            return Some(FoundEditor::Stamped(window.id));
        }
        if fallback.is_none() && window.kind.is_empty() && window.name == legacy {
            fallback = Some(FoundEditor::Legacy(window.id));
        }
    }
    fallback
}

/// Record what forestui opened a window as: its kind, its tag and its path.
/// Set by window id right after `new-window` returns, before the agent
/// engine hears of the window; the engine draws the tag, the editor button
/// and the name uniqueness read the kind and the path back.
fn stamp_window(window_id: &str, kind: WindowKind, tag: &str, path: &str) {
    for (option, value) in [(ts::KIND, kind.as_str()), (ts::TAG, tag), (ts::PATH, path)] {
        tmux(&["set-option", "-w", "-t", window_id, option, value]);
    }
}

/// Record the name a window was born with.
///
/// The title-sync hook reads this to answer one question: did forestui open
/// this window? A window the user made by hand carries no stamp and is left
/// alone. Stamped whether or not the plugin is installed: it is one string on a
/// window that tmux discards when the window closes, and writing it eagerly
/// means installing the plugin later also works for windows already open.
pub fn stamp_birth_name(window_id: &str, window_name: &str) -> bool {
    tmux(&[
        "set-option",
        "-w",
        "-t",
        window_id,
        "@claude_birth_name",
        window_name,
    ])
    .is_some()
}

/// Record which Claude session a window holds.
///
/// Written for every Claude window forestui opens — fresh sessions carry the
/// pre-minted `--session-id`, resumed ones the id being resumed — so window ↔
/// session becomes a recorded fact instead of a guess from mtimes. Everything
/// the live badge, the duplicate-open guard and the pane peek know starts here.
pub fn stamp_session_id(window_id: &str, session_id: &str) -> bool {
    tmux(&[
        "set-option",
        "-w",
        "-t",
        window_id,
        "@claude_session_id",
        session_id,
    ])
    .is_some()
}

/// A window forestui opened for Claude, as the live scan sees it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ClaudeWindow {
    pub window_id: String,
    pub window_name: String,
    /// Whether the pane's foreground process is still Claude (or anything that
    /// is not a shell). `false` means the window is open but Claude exited or
    /// was suspended — the shell prompt is what is running.
    pub running: bool,
    pub session_id: String,
}

/// Shells a Claude window can drop back to. A pane whose foreground command is
/// one of these holds no running Claude — see [`ClaudeWindow::running`].
const SHELLS: [&str; 13] = [
    "zsh", "bash", "sh", "dash", "ash", "ksh", "ksh93", "mksh", "loksh", "yash", "fish", "nu",
    "nushell",
];

/// Whether `pane` is definitely back at a shell prompt — its foreground
/// command is a shell. `false` for anything else, *including* a pane tmux
/// could not be asked about: callers use this to decide a Claude is gone, and
/// "could not tell" must never read as gone.
pub fn pane_is_at_shell(pane: &str) -> bool {
    if pane.is_empty() {
        return false;
    }
    tmux(&[
        "display-message",
        "-p",
        "-t",
        pane,
        "#{pane_current_command}",
    ])
    .map(|out| out.trim().to_string())
    .is_some_and(|command| SHELLS.contains(&command.as_str()))
}

/// Every window on our session that carries a `@claude_session_id` stamp.
///
/// One tmux round trip for the whole session, not one per window: this runs on
/// the same cadence as the session refresh and has to stay that cheap.
pub fn list_claude_windows() -> Vec<ClaudeWindow> {
    let Some(session) = current_session() else {
        return Vec::new();
    };
    let Some(out) = tmux(&[
        "list-windows",
        "-t",
        &session,
        "-F",
        "#{window_id}\t#{pane_current_command}\t#{@claude_session_id}\t#{window_name}",
    ]) else {
        return Vec::new();
    };
    parse_claude_windows(&out)
}

/// Pure form of [`list_claude_windows`], for testing.
fn parse_claude_windows(out: &str) -> Vec<ClaudeWindow> {
    let mut windows = Vec::new();
    for line in out.lines() {
        let mut parts = line.splitn(4, '\t');
        let (Some(id), Some(command), Some(session_id), Some(name)) =
            (parts.next(), parts.next(), parts.next(), parts.next())
        else {
            continue;
        };
        // Windows without the stamp are not Claude windows forestui opened.
        if session_id.is_empty() {
            continue;
        }
        windows.push(ClaudeWindow {
            window_id: id.to_string(),
            // tmux prints a `$` in a name back as `\$`; the name is compared
            // with session titles and handed to the rename dialog.
            window_name: crate::services::tmux_control::unescape_option(name),
            // forestui itself is not Claude either: a stamp left on the
            // window it now runs in (Claude ran there first) must not make
            // forestui's own tab an agent's.
            running: !SHELLS.contains(&command) && command != "forestui",
            session_id: session_id.to_string(),
        });
    }
    windows
}

/// Append `:2`, `:3`, … until the name is unused among windows of `kind`.
/// Kinds do not collide: an editor and a terminal on one worktree are both
/// `repo:wt`, told apart by their tags, while a second Claude window there is
/// `repo:wt:2`.
pub fn find_unique_window_name(base_name: &str, kind: WindowKind) -> String {
    unique_name_among(base_name, &same_kind_names(&window_listing(), kind))
}

/// Pure form of [`find_unique_window_name`]: `existing` holds the names of
/// windows of the same kind only.
pub fn unique_name_among(base_name: &str, existing: &[String]) -> String {
    if !existing.iter().any(|n| n == base_name) {
        return base_name.to_string();
    }
    let mut counter = 2;
    loop {
        let candidate = format!("{base_name}:{counter}");
        if !existing.contains(&candidate) {
            return candidate;
        }
        counter += 1;
    }
}

/// Create a window and select it. `shell_command` runs instead of a shell, so
/// the window closes when the command exits.
/// Create a window and return its id.
///
/// The id, not the name: a name is only unique at the moment it is chosen, and
/// the title-sync hook renames windows behind us, so anything that acts on the
/// window afterwards has to hold something that cannot come to mean a
/// different window.
fn new_window(name: &str, path: &str, shell_command: Option<&str>) -> Option<String> {
    let session = current_session()?;
    let mut args: Vec<&str> = vec![
        "new-window",
        "-t",
        &session,
        "-n",
        name,
        "-c",
        path,
        "-P",
        "-F",
        "#{window_id}",
    ];
    if let Some(cmd) = shell_command {
        args.push(cmd);
    }
    let id = tmux(&args)?.trim().to_string();
    (!id.is_empty()).then_some(id)
}

/// What the editor button did.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum EditorWindow {
    /// A new window, with its id and name.
    Opened(String, String),
    /// The worktree's editor window was already open, and is now selected.
    Reused,
    /// The worktree's editor window is open but could not be selected.
    /// Never a reason to start a second editor on the same files.
    Unreachable,
}

/// Open the editor in a tmux window for `worktree_path`, or select the one
/// already open there — found by its stamps, so a tab the user renamed is
/// still the editor's, and two editors never fight over the same swap files.
pub fn create_editor_window(
    worktree_name: &str,
    worktree_path: &str,
    editor: &str,
) -> Option<EditorWindow> {
    current_session()?;
    if let Some(found) = find_editor(&window_listing(), worktree_path, worktree_name) {
        let (id, legacy) = match found {
            FoundEditor::Stamped(id) => (id, false),
            FoundEditor::Legacy(id) => (id, true),
        };
        if !select_window(&id) {
            return Some(EditorWindow::Unreachable);
        }
        // The previous release's editor gets its kind and path now, so
        // renaming it later cannot hide it from the next press. Not a tag:
        // its name already says `edit:`, and names are left as they are, so
        // its tab stays exactly what that release drew.
        if legacy {
            for (option, value) in [
                (ts::KIND, WindowKind::Edit.as_str()),
                (ts::PATH, worktree_path),
            ] {
                tmux(&["set-option", "-w", "-t", &id, option, value]);
            }
        }
        return Some(EditorWindow::Reused);
    }
    let kind = WindowKind::Edit;
    let name = find_unique_window_name(worktree_name, kind);
    let id = new_window(&name, worktree_path, Some(&format!("{editor} .")))?;
    stamp_window(&id, kind, kind.as_str(), worktree_path);
    Some(EditorWindow::Opened(id, name))
}

/// Open a window of `kind` (always a new one), tagged with its kind.
/// Returns its id and name.
fn create_plain_window(
    kind: WindowKind,
    name: &str,
    path: &str,
    command: Option<&str>,
) -> Option<(String, String)> {
    current_session()?;
    let name = find_unique_window_name(name, kind);
    let id = new_window(&name, path, command)?;
    stamp_window(&id, kind, kind.as_str(), path);
    Some((id, name))
}

/// Open a shell window. Returns its id and name.
pub fn create_shell_window(name: &str, path: &str) -> Option<(String, String)> {
    create_plain_window(WindowKind::Term, name, path, None)
}

/// Open a Midnight Commander window. Returns its id and name.
pub fn create_mc_window(name: &str, path: &str) -> Option<(String, String)> {
    create_plain_window(WindowKind::Files, name, path, Some("mc"))
}

/// A string the shell will read back verbatim, whatever is in it.
///
/// Single quotes are the only shell quoting with no escapes inside them: no
/// `$`, no backtick, and — since this is typed into the window's *interactive*
/// shell — no `!` history expansion either, which double quotes would not stop
/// in zsh. This matters because window names now come from session titles, and
/// a session title can be set by a `SessionStart` hook in a repository's own
/// `.claude/settings.json`, so it is not the user's own text by the time it
/// reaches here.
fn sh_quote(text: &str) -> String {
    format!("'{}'", text.replace('\'', "'\\''"))
}

/// Everything that is not text, removed.
///
/// The line ends up as one line of a file the shell reads, so a control
/// character in it is not a character: a newline inside a window name would
/// end the line and leave the rest standing as a command of its own. Names
/// arrive from session titles, which are not the user's own text, so they are
/// stripped here as well as by the hook that adopts them.
fn single_line(text: &str) -> String {
    text.chars().filter(|c| !c.is_control()).collect()
}

/// Whether a custom command turns Remote Control on by itself — by the long
/// name or by Claude's `--rc` alias, bare or with `=name`. Adding ours on top
/// is not harmless: Claude reads `--remote-control` ahead of `--rc`, so a
/// button's `--rc 'Build box'` would lose its name to our bare flag.
///
/// Whole words, not substrings: `--remote-control-session-name-prefix` only
/// names remote sessions, and a button using it alone still needs the flag.
fn asks_for_remote_control(command: &str) -> bool {
    command.split_whitespace().any(|word| {
        ["--remote-control", "--rc"].iter().any(|flag| {
            word == *flag || word.strip_prefix(flag).is_some_and(|v| v.starts_with('='))
        })
    })
}

/// What a Claude launch asks for, apart from the window it lands in.
///
/// One value rather than a row of positional arguments: most of these are
/// `bool` or `Option<&str>`, and a row of them is one transposition away from
/// a YOLO launch nobody asked for.
#[derive(Debug, Clone, Copy, Default)]
pub struct ClaudeLaunch<'a> {
    /// The session to resume; `None` starts a fresh one.
    pub resume_session_id: Option<&'a str>,
    /// The built-in YOLO button. Ignored for a custom button.
    pub yolo: bool,
    /// A custom button's command, in place of `claude`.
    pub custom_command: Option<&'a str>,
    /// A custom button's tag (the `prefix` field of its settings).
    pub custom_prefix: Option<&'a str>,
    /// Start with Remote Control on (the Settings checkbox).
    pub remote_control: bool,
}

/// The command line a Claude window runs.
///
/// It runs as a job of the window's own interactive shell rather than as the
/// window's command, and that is the point. A window whose only process is
/// Claude has nothing underneath it: Ctrl-C leaves a dead pane, and Claude's
/// own Ctrl-Z suspend stops the process with no shell left to `fg` it back —
/// the session is unreachable and the window is closed to be rid of it.
/// Running Claude as a job makes both land at a prompt, where `fg` resumes and
/// the up arrow restarts.
pub fn claude_command_line(
    launch: &ClaudeLaunch<'_>,
    window_name: &str,
    new_session_id: Option<&str>,
) -> String {
    let mut cmd = launch.custom_command.unwrap_or("claude").to_string();
    // The YOLO flag belongs to the built-in YOLO button only, never to a custom one.
    if launch.yolo && launch.custom_prefix.is_none() {
        cmd.push_str(" --dangerously-skip-permissions");
    }
    // Bare on purpose: with no name, Claude titles the Remote Control session
    // after the session itself — the `-n` name on a fresh launch, the stored
    // title on a resume — and carries `/rename` across. Passing the window's
    // name here would put back the bug the missing `-n` on resume avoids: a
    // `:2` from uniquifying overwriting the real name, remotely this time.
    //
    // The value is optional, so the flag must be followed by another flag,
    // never by a word it could take as its name; `-r` or `-n` always follows.
    // A custom command that asks for it already is left alone.
    if launch.remote_control && !launch.custom_command.is_some_and(asks_for_remote_control) {
        cmd.push_str(" --remote-control");
    }
    if let Some(id) = launch.resume_session_id {
        // No -n here on purpose. A resumed session already carries the name it
        // was given, and passing one would overwrite it — with the *window's*
        // name, which may have picked up a `:2` from uniquifying against a
        // window still open for the same conversation. The hook adopts the
        // stored name onto the window instead.
        //
        // Quoted like the window name: a resume id is a transcript's filename
        // stem, which forestui read off disk rather than wrote.
        cmd.push_str(&format!(" -r {}", sh_quote(id)));
    } else {
        // Claude renders this in the prompt box from the first frame, which no
        // hook can do: a title set before the session's UI is live is stored
        // but never drawn.
        cmd.push_str(&format!(" -n {}", sh_quote(window_name)));
        // The pre-minted id, so the window knows which session it holds from
        // birth instead of forestui guessing later from transcript mtimes.
        if let Some(id) = new_session_id {
            cmd.push_str(&format!(" --session-id {}", sh_quote(id)));
        }
    }
    single_line(&cmd)
}

/// The tail every generated startup file ends with.
///
/// `set -m` is the load-bearing line. Without it a command run from a startup
/// file is not a job: bash hands it the shell's own ignored `SIGTSTP`, so
/// Ctrl-Z does nothing at all and — because the shell is not waiting for a
/// stoppable child either — the window wedges with no way back. With it, the
/// command is a job in its own process group, which is what makes Ctrl-Z leave
/// a stopped job and a prompt, and `fg` bring it back. zsh already runs
/// interactive shells this way; saying so costs nothing and makes the file
/// mean the same thing everywhere.
///
/// The birth stamp is written here, from inside the window, for the reason it
/// always was: the shell starts Claude on its own, so a stamp forestui sends
/// after `new-window` returns is a separate tmux call that a fast-starting
/// Claude can beat to its first hook.
fn startup_tail(window_name: &str, session_id: &str, line: &str) -> String {
    // The session-id stamp rides along for the same reason as the birth name:
    // written from inside the window, ahead of the command, it cannot lose a
    // race to anything reading window options once Claude is up.
    format!(
        "tmux set-option -w @claude_birth_name {} >/dev/null 2>&1\n\
         tmux set-option -w @claude_session_id {} >/dev/null 2>&1\n\
         set -m\n{line}\n",
        sh_quote(window_name),
        sh_quote(session_id)
    )
}

/// The user's own startup files, as the generated ones have to name them.
struct ShellHome {
    home: String,
    zdotdir: Option<String>,
    env_file: Option<String>,
}

impl ShellHome {
    fn from_env() -> Self {
        Self {
            home: std::env::var("HOME").unwrap_or_default(),
            zdotdir: std::env::var("ZDOTDIR").ok().filter(|v| !v.is_empty()),
            env_file: std::env::var("ENV").ok().filter(|v| !v.is_empty()),
        }
    }
}

/// A shell that has been pointed at a startup file forestui wrote.
struct Startup {
    /// Files to write before the window is created, in order.
    files: Vec<(PathBuf, String)>,
    /// The command tmux runs for the window.
    command: String,
}

/// Point `shell` at a startup file that runs `line`, or `None` if this shell
/// has no hook we know.
///
/// Every one of these hooks *replaces* one of the user's own files rather than
/// adding to it — a new `ZDOTDIR` hides `.zshenv` and `.zshrc`, `--rcfile`
/// stands in for `.bashrc`, `ENV` for whatever `ENV` already named — so each
/// generated file sources the file it displaced. What the window ends up with
/// is the environment `$SHELL -ic` used to give it: the same interactive,
/// non-login startup, with the command running as a job at the end of it.
///
/// The generated files delete themselves as soon as the shell has read what it
/// needs, so a window that is never closed does not leave one behind.
fn startup_for(
    shell: &str,
    dir: &Path,
    home: &ShellHome,
    window_name: &str,
    session_id: &str,
    line: &str,
    remembered_line: &str,
) -> Option<Startup> {
    let base = Path::new(shell).file_name()?.to_str()?;
    let dir_str = dir.to_str()?;
    // Typing the command used to put it in the shell's history for free, and
    // that is worth keeping: after Ctrl-C the up arrow is the shortest way
    // back into a session. Only the shells with a builtin for it get one.
    //
    // What is remembered is not always what ran: a fresh session launches
    // with a pre-minted `--session-id`, and Claude refuses that flag once the
    // session exists ("Session ID is already in use") — which is exactly the
    // state an up-arrow rerun happens in. The caller hands the resume form
    // instead, so the up arrow goes back into the same conversation rather
    // than into an error.
    //
    // When it is remembered matters as much. zsh reads `HISTFILE` only after
    // its startup files, and Claude runs *inside* this one — so a line pushed
    // from here lands under the whole loaded file, and under `share_history`
    // the up arrow instead finds whatever line another window's shell wrote
    // last: a different conversation that looks like the right one. zsh
    // therefore pushes from a one-shot `precmd` hook, at the first prompt
    // after Claude exits or is suspended, once the file is loaded. bash reads
    // its history before the rc file, so its line is already on top.
    let remembered = match base {
        "zsh" => format!(
            "__forestui_remember() {{\n\
             \x20 print -s -- {}\n\
             \x20 precmd_functions=(${{precmd_functions:#__forestui_remember}})\n\
             \x20 unfunction __forestui_remember\n\
             }}\n\
             precmd_functions+=(__forestui_remember)\n",
            sh_quote(remembered_line)
        ),
        "bash" => format!("history -s {}\n", sh_quote(remembered_line)),
        _ => String::new(),
    };
    let tail = format!(
        "{remembered}{}",
        startup_tail(window_name, session_id, line)
    );
    let tail = tail.as_str();
    let sweep = format!("rm -rf {}\n", sh_quote(dir_str));
    let source = |path: String| {
        let quoted = sh_quote(&path);
        format!("[ -f {quoted} ] && . {quoted}\n")
    };

    match base {
        "zsh" => {
            // `.zshenv` is read for every shell and `.zshrc` for interactive
            // ones, so both are hidden by the new ZDOTDIR and both come back
            // here. ZDOTDIR itself is restored before the user's `.zshrc` runs
            // — a configuration that keys a cache or a plugin directory off it
            // must not see forestui's temporary one.
            let zdot = home.zdotdir.clone().unwrap_or_else(|| home.home.clone());
            let files = vec![
                (dir.join(".zshenv"), source(format!("{zdot}/.zshenv"))),
                (
                    dir.join(".zshrc"),
                    format!(
                        "ZDOTDIR={}\n{sweep}{}{tail}",
                        sh_quote(&zdot),
                        source(format!("{zdot}/.zshrc"))
                    ),
                ),
            ];
            Some(Startup {
                files,
                command: format!("env ZDOTDIR={} {} -i", sh_quote(dir_str), sh_quote(shell)),
            })
        }
        "bash" => {
            let rc = dir.join("rc");
            let rc_str = rc.to_str()?.to_string();
            Some(Startup {
                files: vec![(
                    rc,
                    format!("{sweep}{}{tail}", source(format!("{}/.bashrc", home.home))),
                )],
                command: format!("{} --rcfile {} -i", sh_quote(shell), sh_quote(&rc_str)),
            })
        }
        // The POSIX interactive startup file, which is whatever `ENV` names.
        "sh" | "dash" | "ash" | "ksh" | "ksh93" | "mksh" | "loksh" | "yash" => {
            let rc = dir.join("rc");
            let rc_str = rc.to_str()?.to_string();
            let inherited = home.env_file.clone().map(source).unwrap_or_default();
            Some(Startup {
                files: vec![(rc, format!("{sweep}{inherited}{tail}"))],
                command: format!("env ENV={} {} -i", sh_quote(&rc_str), sh_quote(shell)),
            })
        }
        // fish, nushell and friends: no hook here that has been tested, so the
        // line is typed into a plain shell instead. Nothing is lost but the
        // typing.
        _ => None,
    }
}

/// Write the startup files for this launch, or `None` to fall back to typing.
fn prepare_startup(
    window_name: &str,
    session_id: &str,
    line: &str,
    remembered_line: &str,
) -> Option<Startup> {
    let shell = std::env::var("SHELL").ok().filter(|s| !s.is_empty())?;
    let dir = std::env::temp_dir().join(format!(
        "forestui-launch-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or_default()
    ));
    let startup = startup_for(
        &shell,
        &dir,
        &ShellHome::from_env(),
        window_name,
        session_id,
        line,
        remembered_line,
    )?;

    // A launch that cannot write its files is not an error to show anyone:
    // typing the line still works, so fall back to it.
    std::fs::create_dir_all(&dir).ok()?;
    for (path, contents) in &startup.files {
        std::fs::write(path, contents).ok()?;
    }
    Some(startup)
}

/// Type a line into a window's shell and run it.
///
/// The fallback for a shell with no startup hook of its own. Two calls, because
/// `-l` sends its arguments as literal characters — the only way to keep a
/// command line from being read as key names — and `Enter` is precisely a key
/// name.
fn send_line(window_id: &str, line: &str) -> bool {
    tmux(&["send-keys", "-t", window_id, "-l", "--", line]).is_some()
        && tmux(&["send-keys", "-t", window_id, "Enter"]).is_some()
}

/// The name a Claude window opens with.
///
/// A fresh session gets the bare `<repo>:<worktree>`, whichever button
/// opened it: the name is one string shared with the Claude session and its
/// Remote Control name, and the launcher describes one run, not the
/// conversation — it is the tab's tag instead. A resumed session keeps its
/// own name verbatim, even one an older release gave a `yolo:` prefix:
/// names are the user's text, and forestui never parses them.
pub fn opening_window_name(seed: Option<&str>, worktree_name: &str) -> String {
    seed.unwrap_or(worktree_name).to_string()
}

/// The line a Claude window runs, and the line its shell history remembers.
///
/// For a resume the two are the same line. For a fresh session the history
/// gets the resume form of the same id, because `--session-id` refuses to run
/// once the session exists and the up arrow exists for the second run — see
/// `startup_for`. Everything else rides along, Remote Control included: the up
/// arrow after a Ctrl-C should bring the session back as it was, reachable
/// from the phone.
fn launch_lines(
    launch: &ClaudeLaunch<'_>,
    window_name: &str,
    session_id: &str,
) -> (String, String) {
    let line = claude_command_line(
        launch,
        window_name,
        launch.resume_session_id.is_none().then_some(session_id),
    );
    let remembered = claude_command_line(
        &ClaudeLaunch {
            resume_session_id: Some(session_id),
            ..*launch
        },
        window_name,
        None,
    );
    (line, remembered)
}

impl ClaudeLaunch<'_> {
    /// The tab tag: the custom button's own, else which built-in button.
    pub fn tag(&self) -> &str {
        match (self.custom_prefix, self.yolo) {
            (Some(tag), _) => tag,
            (None, true) => "yolo",
            (None, false) => "claude",
        }
    }
}

/// Create a tmux window running Claude Code. Returns its id and name.
pub fn create_claude_window(
    base_name: &str,
    path: &str,
    launch: ClaudeLaunch<'_>,
) -> Option<(String, String)> {
    let resume_session_id = launch.resume_session_id;
    current_session()?;

    // The window knows its session from birth, both ways round: a fresh
    // session runs under an id forestui minted and passed as `--session-id`,
    // a resumed one under the id being resumed. Either way the stamp makes
    // "which window holds this conversation" a lookup, not a heuristic.
    let minted;
    let session_id = match resume_session_id {
        Some(id) => id,
        None => {
            minted = uuid::Uuid::new_v4().to_string();
            &minted
        }
    };

    let window_name = find_unique_window_name(base_name, WindowKind::Claude);
    let (line, remembered) = launch_lines(&launch, &window_name, session_id);

    match prepare_startup(&window_name, session_id, &line, &remembered) {
        // The window's command is the user's shell, interactive, reading a
        // startup file that ends in the Claude command. Nothing is typed, so
        // there is nothing to race the shell's startup.
        Some(startup) => {
            let id = new_window(&window_name, path, Some(&startup.command))?;
            stamp_window(&id, WindowKind::Claude, launch.tag(), path);
            // Belt and braces: the stamps inside the startup file are what
            // order correctly, this covers a shell that never read them.
            // Same values either way.
            stamp_birth_name(&id, &window_name);
            stamp_session_id(&id, session_id);
            Some((id, window_name))
        }
        // A shell with no startup hook we know. The window runs the plain
        // default shell and the line is typed into it — stamped first, which
        // orders it: Claude cannot reach its first hook until keys that have
        // not been sent yet arrive.
        None => {
            let id = new_window(&window_name, path, None)?;
            stamp_window(&id, WindowKind::Claude, launch.tag(), path);
            stamp_birth_name(&id, &window_name);
            stamp_session_id(&id, session_id);
            send_line(&id, &line).then_some((id, window_name))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The bug this replaced: a forestui opened on a second forest created its
    /// windows in the *first* forestui's session, because ungrouped sessions
    /// report an empty group and the scan then ranged over the whole server,
    /// returning whichever terminal the user had touched most recently.
    #[test]
    fn a_client_outside_our_group_never_wins() {
        let clients = "100 $1 ours\n900 $2 someone-else\n300 $3 ours\n";
        assert_eq!(most_active_in_group(clients, "ours", "$9"), "$3");
    }

    /// An ungrouped session short-circuits before this is reached, but a group
    /// whose clients have all detached must still answer with our own session
    /// rather than someone else's.
    #[test]
    fn our_own_session_is_the_fallback() {
        assert_eq!(most_active_in_group("900 $2 other\n", "ours", "$7"), "$7");
        assert_eq!(most_active_in_group("", "ours", "$7"), "$7");
        assert_eq!(most_active_in_group("garbage\n", "ours", "$7"), "$7");
    }

    /// Within our own group the windows are shared, so the most recently active
    /// client is the right one: the window opens where the user is looking.
    #[test]
    fn the_most_recently_active_client_in_our_group_wins() {
        let clients = "100 $1 ours\n500 $2 ours\n300 $3 ours\n";
        assert_eq!(most_active_in_group(clients, "ours", "$1"), "$2");
    }

    /// The window name and the session name are one string. Resuming must not
    /// re-apply anything, or a session resumed a few times would accrete
    /// launchers; a name an older release gave a prefix stays exactly as it is.
    #[test]
    fn a_resumed_session_keeps_its_name_verbatim() {
        assert_eq!(
            opening_window_name(Some("yolo:forestuiNAMESYNC"), "repo:wt"),
            "yolo:forestuiNAMESYNC"
        );
        assert_eq!(
            opening_window_name(Some("retry loop"), "repo:wt"),
            "retry loop"
        );

        // Resuming the same session again is a fixed point.
        let once = opening_window_name(Some("demo:wt"), "demo:wt");
        assert_eq!(opening_window_name(Some(&once), "demo:wt"), once);
    }

    /// A fresh window is the bare `<repo>:<worktree>` whatever launched it;
    /// the launcher is the tag, and the `-n` name every launcher passes is the
    /// bare name too.
    #[test]
    fn fresh_windows_are_named_after_the_worktree_alone() {
        assert_eq!(opening_window_name(None, "repo:wt"), "repo:wt");
        let plain = ClaudeLaunch::default();
        let yolo = ClaudeLaunch {
            yolo: true,
            ..plain
        };
        let custom = ClaudeLaunch {
            custom_command: Some("claude --model opus"),
            custom_prefix: Some("opus"),
            ..plain
        };
        assert_eq!(plain.tag(), "claude");
        assert_eq!(yolo.tag(), "yolo");
        assert_eq!(custom.tag(), "opus");
        assert_eq!(
            ClaudeLaunch {
                yolo: true,
                ..custom
            }
            .tag(),
            "opus",
            "a custom button is never YOLO"
        );
        for launch in [plain, yolo, custom] {
            let name = opening_window_name(None, "repo:wt");
            let line = claude_command_line(&launch, &name, None);
            assert!(line.ends_with(" -n 'repo:wt'"), "{line}");
        }
    }

    /// The test binary inherits the developer's own `TMUX`/`TMUX_PANE`, and
    /// the developer working on forestui is running forestui — so a test that
    /// reaches any tmux command is touching their live server. The gate in
    /// `tmux()` makes every such call answer as if there were no tmux at all.
    /// This assertion is the proof precisely when the suite runs inside tmux
    /// (where it once opened a real window), and trivially true outside.
    #[test]
    fn no_test_can_reach_a_real_tmux_server() {
        assert!(current_session().is_none(), "the cfg!(test) gate is gone");
        assert!(!rename_window_by_id("@0", "forestui-test-probe"));
        assert!(!select_window("@0"));
        assert!(list_claude_windows().is_empty());
        assert!(
            create_claude_window("forestui-test-probe", "/tmp", ClaudeLaunch::default()).is_none()
        );
    }

    #[test]
    fn tui_editor_detection() {
        assert!(is_tui_editor("vim"));
        assert!(is_tui_editor("emacs -nw"));
        assert!(!is_tui_editor("code"));
        assert!(!is_tui_editor(""));
    }

    /// "Could not tell" never reads as "Claude is gone": a pane with no id
    /// (no heartbeat) or one tmux cannot be asked about is not at a shell.
    #[test]
    fn an_unknown_pane_is_never_at_a_shell() {
        assert!(!pane_is_at_shell(""));
        // Unit tests never connect to tmux, so every question fails.
        assert!(!pane_is_at_shell("%1"));
    }

    #[test]
    fn unique_window_names() {
        let existing = vec!["a".to_string(), "a:2".to_string()];
        assert_eq!(unique_name_among("b", &existing), "b");
        assert_eq!(unique_name_among("a", &existing), "a:3");
    }

    /// Names are unique within a kind only: an editor and a terminal on the
    /// same worktree share its name, while Claude windows count among
    /// themselves.
    #[test]
    fn names_collide_within_a_kind_only() {
        let listing = "@1\tclaude\t/w/wt\ts-1\trepo:wt\n\
                       @2\tedit\t/w/wt\t\trepo:wt\n\
                       @3\tterm\t/w/wt\t\trepo:wt\n\
                       @4\tclaude\t/w/wt\ts-2\trepo:wt:2\n\
                       @5\t\t\t\trepo:wt\n\
                       @6\t\t\ts-3\tfix bug\n";
        let claude = same_kind_names(listing, WindowKind::Claude);
        assert_eq!(unique_name_among("repo:wt", &claude), "repo:wt:3");
        assert_eq!(
            unique_name_among("fix bug", &claude),
            "fix bug:2",
            "a Claude window the previous release opened counts as one"
        );
        let files = same_kind_names(listing, WindowKind::Files);
        assert_eq!(
            unique_name_among("repo:wt", &files),
            "repo:wt",
            "other kinds and unstamped windows never cause a suffix"
        );
        let term = same_kind_names(listing, WindowKind::Term);
        assert_eq!(unique_name_among("repo:wt", &term), "repo:wt:2");
    }

    /// The editor button finds its window by kind and path, then by the
    /// previous release's exact name, and never takes a terminal for it.
    #[test]
    fn the_editor_window_is_found_by_its_stamps() {
        let stamped = |id: &str| Some(FoundEditor::Stamped(id.into()));
        let listing = "@1\tterm\t/w/wt\t\trepo:wt\n\
                       @2\t\t\t\tedit:repo:wt\n\
                       @3\tedit\t/w/wt\t\trenamed by hand\n\
                       @4\tedit\t/w/other\t\trepo:other\n";
        assert_eq!(
            find_editor(listing, "/w/wt", "repo:wt"),
            stamped("@3"),
            "kind and path win over the legacy name, whatever the tab says"
        );
        let legacy_only = "@1\tterm\t/w/wt\t\trepo:wt\n@2\t\t\t\tedit:repo:wt\n";
        assert_eq!(
            find_editor(legacy_only, "/w/wt", "repo:wt"),
            Some(FoundEditor::Legacy("@2".into()))
        );
        let terminal_only = "@1\tterm\t/w/wt\t\trepo:wt\n";
        assert_eq!(find_editor(terminal_only, "/w/wt", "repo:wt"), None);
        // A stamped window that happens to carry the old name is another
        // kind's, not a legacy editor.
        let other_kind = "@1\tterm\t/w/x\t\tedit:repo:wt\n";
        assert_eq!(find_editor(other_kind, "/w/wt", "repo:wt"), None);
        // A name with a tab in it does not shift the fields before it.
        let tabbed = "@7\tedit\t/w/wt\t\tname\twith tab\n";
        assert_eq!(find_editor(tabbed, "/w/wt", "x"), stamped("@7"));
        // tmux prints a `$` back as `\$`, in paths and names alike.
        let dollar = "@8\tedit\t/w/a\\$b\t\tx\n@9\t\t\t\tedit:a\\$b:wt\n";
        assert_eq!(find_editor(dollar, "/w/a$b", "x"), stamped("@8"));
        assert_eq!(
            find_editor(dollar, "/elsewhere", "a$b:wt"),
            Some(FoundEditor::Legacy("@9".into()))
        );
        let names = same_kind_names("@1\tterm\t/w\t\ta\\$b:wt\n", WindowKind::Term);
        assert_eq!(unique_name_among("a$b:wt", &names), "a$b:wt:2");
    }

    #[test]
    fn claude_command_building() {
        let build = |resume_session_id, yolo, custom_command, custom_prefix| {
            claude_command_line(
                &ClaudeLaunch {
                    resume_session_id,
                    yolo,
                    custom_command,
                    custom_prefix,
                    remote_control: false,
                },
                "repo:wt",
                None,
            )
        };

        // A fresh session is named at launch; a resumed one keeps its own name.
        assert_eq!(build(None, false, None, None), "claude -n 'repo:wt'");
        assert_eq!(
            build(None, true, None, None),
            "claude --dangerously-skip-permissions -n 'repo:wt'"
        );
        assert_eq!(
            build(Some("abc123"), false, None, None),
            "claude -r 'abc123'"
        );
        // A resume id is a transcript filename stem — read off disk, not
        // written by forestui — so it is quoted like every other foreign
        // string that reaches a shell.
        assert_eq!(
            build(Some("x; rm -rf ~"), false, None, None),
            "claude -r 'x; rm -rf ~'"
        );
        // A custom button never gets the YOLO flag appended.
        assert_eq!(
            build(None, true, Some("claude --model opus"), Some("opus")),
            "claude --model opus -n 'repo:wt'"
        );
    }

    /// A fresh session runs under the id forestui minted, so the window knows
    /// which session it holds from birth. A resumed session must never get the
    /// flag — it already *has* an id, and `--session-id` alongside `-r` would
    /// be a contradiction for Claude to resolve.
    #[test]
    fn a_preminted_session_id_reaches_fresh_sessions_only() {
        assert_eq!(
            claude_command_line(&ClaudeLaunch::default(), "repo:wt", Some("id-123")),
            "claude -n 'repo:wt' --session-id 'id-123'"
        );
        let resume = ClaudeLaunch {
            resume_session_id: Some("abc"),
            ..ClaudeLaunch::default()
        };
        assert_eq!(
            claude_command_line(&resume, "repo:wt", Some("id-123")),
            "claude -r 'abc'"
        );
    }

    /// Remote Control is passed bare, never with a name. Claude titles the
    /// remote session after the session itself — verified against a phone for
    /// a fresh `-n` launch, a resume with no `-n`, and a `/rename` — so a name
    /// here could only disagree with it, and on a resume would be the window's
    /// possibly `:2`-suffixed name.
    #[test]
    fn remote_control_is_passed_bare_on_every_built_in_launch() {
        let rc = ClaudeLaunch {
            remote_control: true,
            ..ClaudeLaunch::default()
        };
        assert_eq!(
            claude_command_line(&rc, "repo:wt", Some("id-1")),
            "claude --remote-control -n 'repo:wt' --session-id 'id-1'"
        );
        assert_eq!(
            claude_command_line(&ClaudeLaunch { yolo: true, ..rc }, "repo:wt", None),
            "claude --dangerously-skip-permissions --remote-control -n 'repo:wt'"
        );
        let resume = ClaudeLaunch {
            resume_session_id: Some("abc"),
            ..rc
        };
        assert_eq!(
            claude_command_line(&resume, "repo:wt:2", None),
            "claude --remote-control -r 'abc'"
        );
        assert_eq!(
            claude_command_line(
                &ClaudeLaunch {
                    yolo: true,
                    ..resume
                },
                "repo:wt",
                None
            ),
            "claude --dangerously-skip-permissions --remote-control -r 'abc'"
        );

        // Off means absent, not `--remote-control=false` or similar.
        assert!(
            !claude_command_line(&ClaudeLaunch::default(), "repo:wt", None)
                .contains("remote-control")
        );
    }

    /// `--remote-control [name]` takes an optional value, so whatever follows
    /// the flag is at risk of becoming the remote session's name. It must
    /// always be followed by another flag.
    #[test]
    fn remote_control_is_never_followed_by_a_bare_word() {
        let custom = [None, Some(("claude --model opus", "opus"))];
        for resume_session_id in [None, Some("abc")] {
            for (yolo, custom) in [false, true]
                .into_iter()
                .flat_map(|y| custom.map(|c| (y, c)))
            {
                let launch = ClaudeLaunch {
                    resume_session_id,
                    yolo,
                    custom_command: custom.map(|(command, _)| command),
                    custom_prefix: custom.map(|(_, prefix)| prefix),
                    remote_control: true,
                };
                let line = claude_command_line(&launch, "repo:wt", Some("id-1"));
                let words: Vec<&str> = line.split(' ').collect();
                let at = words
                    .iter()
                    .position(|w| *w == "--remote-control")
                    .expect("the flag is there");
                assert!(
                    words.get(at + 1).is_some_and(|next| next.starts_with('-')),
                    "{line:?}: the flag could take the next word as its name"
                );
            }
        }
    }

    /// The history line is how a session comes back after a Ctrl-C, so it
    /// must come back with Remote Control still on — otherwise the one restart
    /// the user did not plan is the one that leaves the phone unable to reach it.
    #[test]
    fn the_history_line_keeps_remote_control() {
        let fresh = ClaudeLaunch {
            yolo: true,
            remote_control: true,
            ..ClaudeLaunch::default()
        };
        let (line, remembered) = launch_lines(&fresh, "repo:wt", "id-1");
        assert_eq!(
            line,
            "claude --dangerously-skip-permissions --remote-control -n 'repo:wt' --session-id 'id-1'"
        );
        assert_eq!(
            remembered,
            "claude --dangerously-skip-permissions --remote-control -r 'id-1'"
        );

        let resume = ClaudeLaunch {
            resume_session_id: Some("id-2"),
            remote_control: true,
            ..ClaudeLaunch::default()
        };
        let (line, remembered) = launch_lines(&resume, "repo:wt", "id-2");
        assert_eq!(line, "claude --remote-control -r 'id-2'");
        assert_eq!(remembered, line);
    }

    /// A custom button is Claude too — it already gets `-n`, `-r` and
    /// `--session-id` appended — so it gets Remote Control with the rest. A
    /// command that asks for it already is not handed it twice.
    #[test]
    fn custom_buttons_get_remote_control_once() {
        let custom = ClaudeLaunch {
            custom_command: Some("claude --model opus"),
            custom_prefix: Some("opus"),
            remote_control: true,
            ..ClaudeLaunch::default()
        };
        assert_eq!(
            claude_command_line(&custom, "opus:wt", None),
            "claude --model opus --remote-control -n 'opus:wt'"
        );

        let already = ClaudeLaunch {
            custom_command: Some("claude --remote-control --model opus"),
            ..custom
        };
        assert_eq!(
            claude_command_line(&already, "opus:wt", None),
            "claude --remote-control --model opus -n 'opus:wt'"
        );

        // Asking by another spelling counts too; `--rc` is Claude's alias, and
        // a second flag would override the name the button gave it.
        for asked in [
            "claude --rc 'Build box'",
            "claude --rc",
            "claude --rc=box",
            "claude --remote-control=box",
        ] {
            let launch = ClaudeLaunch {
                custom_command: Some(asked),
                ..custom
            };
            assert_eq!(
                claude_command_line(&launch, "opus:wt", None),
                format!("{asked} -n 'opus:wt'"),
                "{asked:?} was handed a second flag"
            );
        }

        // Naming the remote sessions is not asking for Remote Control.
        let prefix_only = ClaudeLaunch {
            custom_command: Some("claude --remote-control-session-name-prefix box"),
            ..custom
        };
        assert_eq!(
            claude_command_line(&prefix_only, "opus:wt", None),
            "claude --remote-control-session-name-prefix box --remote-control -n 'opus:wt'"
        );

        // The YOLO flag still stays off a custom button, Remote Control or not.
        assert_eq!(
            claude_command_line(
                &ClaudeLaunch {
                    yolo: true,
                    ..custom
                },
                "opus:wt",
                None
            ),
            "claude --model opus --remote-control -n 'opus:wt'"
        );
    }

    /// The live scan trusts only stamped windows, and decides "running" from
    /// the pane's foreground command: a shell at the prompt is an open window
    /// whose Claude has exited, not a live session.
    #[test]
    fn claude_window_names_are_unescaped() {
        let windows = parse_claude_windows("@1\tnode\tsess-a\tcost \\$5\n");
        assert_eq!(windows[0].window_name, "cost $5");
    }

    #[test]
    fn claude_windows_parse_from_stamps_and_foreground_command() {
        let out = "@1\tnode\tsess-a\trepo:wt\n\
                   @2\tzsh\tsess-b\tyolo:other\n\
                   @3\tvim\t\tedit:wt\n\
                   @4\tforestui\tsess-c\tforestui\n\
                   garbage-line\n";
        let windows = parse_claude_windows(out);
        assert_eq!(windows.len(), 3, "unstamped windows are not Claude's");
        assert!(
            !windows[2].running,
            "forestui in a stamped window is not Claude"
        );
        assert_eq!(windows[0].session_id, "sess-a");
        assert!(windows[0].running);
        assert_eq!(windows[0].window_name, "repo:wt");
        assert_eq!(windows[1].session_id, "sess-b");
        assert!(!windows[1].running, "a shell at the prompt is not running");
    }

    /// Window names may contain tabs? They cannot — but the name field is last
    /// in the format string on purpose, so a name containing the separator
    /// still parses: `splitn(4)` leaves everything after the third tab intact.
    #[test]
    fn a_tab_in_a_window_name_does_not_shift_fields() {
        let windows = parse_claude_windows("@1\tnode\tsess-a\tweird\tname\n");
        assert_eq!(windows[0].window_name, "weird\tname");
    }

    /// Window names come from session titles, and a session title can be set by
    /// a `SessionStart` hook living in a repository's own `.claude/settings.json`
    /// — so cloning a repository must not be able to run code here. Proven by
    /// handing each name to a real shell and reading back what it made of it.
    #[test]
    fn a_hostile_window_name_stays_data() {
        for hostile in [
            "$(touch /tmp/forestui-pwned)",
            "`touch /tmp/forestui-pwned`",
            "'; touch /tmp/forestui-pwned; '",
            "it's",
            "a!b",
            "back\\slash",
            "repo:wt",
        ] {
            let out = std::process::Command::new("/bin/sh")
                .arg("-c")
                .arg(format!("printf %s {}", sh_quote(hostile)))
                .output()
                .expect("the shell runs");
            assert_eq!(
                String::from_utf8_lossy(&out.stdout),
                hostile,
                "{hostile:?} did not survive as literal text"
            );
        }
        assert!(
            !std::path::Path::new("/tmp/forestui-pwned").exists(),
            "a window name executed a command"
        );

        // And the name is still literal in the line the window is given.
        assert_eq!(
            claude_command_line(&ClaudeLaunch::default(), "$(id); rm -rf /", None),
            "claude -n '$(id); rm -rf /'"
        );
    }

    /// The line becomes one line of a file a shell reads, so a newline in it
    /// would end that line and leave the rest standing as a command of its
    /// own — from a window name forestui did not write. Control characters
    /// never survive that far.
    #[test]
    fn a_newline_in_a_name_cannot_smuggle_a_command() {
        let built = claude_command_line(&ClaudeLaunch::default(), "wt'\nrm -rf /\n#", None);
        assert!(!built.contains('\n'), "a newline survived: {built:?}");
        assert_eq!(built, "claude -n 'wt'\\''rm -rf /#'");
    }

    fn home() -> ShellHome {
        ShellHome {
            home: "/home/u".into(),
            zdotdir: None,
            env_file: None,
        }
    }

    /// Each hook replaces one of the user's own startup files, so each
    /// generated file has to source the file it displaced. Getting this wrong
    /// is invisible until someone's aliases or PATH quietly stop applying in
    /// Claude windows only.
    #[test]
    fn a_generated_startup_file_sources_the_one_it_replaced() {
        let dir = Path::new("/tmp/launch");
        let tail = startup_tail("repo:wt", "sess-1", "claude");
        let tail = tail.as_str();

        let zsh = startup_for(
            "/usr/bin/zsh",
            dir,
            &home(),
            "repo:wt",
            "sess-1",
            "claude",
            "claude -r 'sess-1'",
        )
        .expect("zsh is known");
        assert_eq!(zsh.command, "env ZDOTDIR='/tmp/launch' '/usr/bin/zsh' -i");
        let names: Vec<_> = zsh.files.iter().map(|(p, _)| p.clone()).collect();
        assert_eq!(names, vec![dir.join(".zshenv"), dir.join(".zshrc")]);
        assert!(zsh.files[0].1.contains("'/home/u/.zshenv'"));
        // ZDOTDIR is put back before the user's own file runs.
        assert!(zsh.files[1].1.starts_with("ZDOTDIR='/home/u'\n"));
        assert!(zsh.files[1].1.contains("'/home/u/.zshrc'"));
        assert!(zsh.files[1].1.ends_with(tail));

        let bash = startup_for(
            "/bin/bash",
            dir,
            &home(),
            "repo:wt",
            "sess-1",
            "claude",
            "claude -r 'sess-1'",
        )
        .expect("bash is known");
        assert_eq!(bash.command, "'/bin/bash' --rcfile '/tmp/launch/rc' -i");
        assert!(bash.files[0].1.contains("'/home/u/.bashrc'"));
        assert!(bash.files[0].1.ends_with(tail));

        let sh = startup_for(
            "/bin/dash",
            dir,
            &home(),
            "repo:wt",
            "sess-1",
            "claude",
            "claude -r 'sess-1'",
        )
        .expect("dash is known");
        assert_eq!(sh.command, "env ENV='/tmp/launch/rc' '/bin/dash' -i");
        assert!(sh.files[0].1.ends_with(tail));

        // The command lands in the shell's history where there is a builtin
        // for it, so the up arrow restarts a session that was interrupted —
        // and what is remembered is the *resume* form, because a fresh
        // session's `--session-id` refuses to run a second time and the up
        // arrow exists precisely for the second run.
        let expected_zsh = format!("  print -s -- {}\n", sh_quote("claude -r 'sess-1'"));
        let expected_bash = format!("history -s {}", sh_quote("claude -r 'sess-1'"));
        assert!(zsh.files[1].1.contains(&expected_zsh), "{}", zsh.files[1].1);
        assert!(
            bash.files[0].1.contains(&expected_bash),
            "{}",
            bash.files[0].1
        );
        assert!(!sh.files[0].1.contains("history"));

        // A shell whose ENV already names a file keeps reading it.
        let inherited = ShellHome {
            env_file: Some("/home/u/.shinit".into()),
            ..home()
        };
        let sh = startup_for(
            "/bin/sh",
            dir,
            &inherited,
            "repo:wt",
            "sess-1",
            "claude",
            "claude -r 'sess-1'",
        )
        .expect("sh is known");
        assert!(sh.files[0].1.contains("'/home/u/.shinit'"));
    }

    /// The remembered line has to be the *first* thing the up arrow finds once
    /// Claude is gone — above the history file the shell loads, and above a
    /// line another window's shell wrote while this session ran. zsh reads its
    /// history file only after the startup file that runs Claude, which buried
    /// the line under the whole file and let the up arrow resume a different
    /// conversation. Driven through the real shells, since the order is the
    /// shell's doing, not ours; a shell that is not installed is skipped.
    #[test]
    fn the_remembered_line_is_the_newest_history_entry() {
        use std::io::Write;
        use std::process::{Command, Stdio};

        for shell in ["zsh", "bash"] {
            let Some(path) = std::env::var_os("PATH").and_then(|paths| {
                std::env::split_paths(&paths)
                    .map(|dir| dir.join(shell))
                    .find(|candidate| candidate.is_file())
            }) else {
                eprintln!("{shell} is not installed; skipping");
                continue;
            };
            let home = tempfile::tempdir().expect("tempdir");
            let root = home.path();
            // The startup file stamps the window through tmux. A stub answers
            // instead, so this can never reach a real server.
            let bin = root.join("bin");
            std::fs::create_dir(&bin).expect("bin dir");
            let stub = bin.join("tmux");
            std::fs::write(&stub, "#!/bin/sh\nexit 0\n").expect("tmux stub");
            let mut mode = std::fs::metadata(&stub).expect("stub").permissions();
            std::os::unix::fs::PermissionsExt::set_mode(&mut mode, 0o755);
            std::fs::set_permissions(&stub, mode).expect("chmod");

            let (history, rc, old, other) = if shell == "zsh" {
                (
                    root.join(".zsh_history"),
                    (
                        root.join(".zshrc"),
                        "HISTFILE=$HOME/.zsh_history; HISTSIZE=100; SAVEHIST=100\n\
                         setopt share_history extended_history hist_ignore_space\n",
                    ),
                    ": 1:0;echo old\n",
                    ": 3:0;claude -r OTHER",
                )
            } else {
                (
                    root.join(".bash_history"),
                    (
                        root.join(".bashrc"),
                        "HISTFILE=$HOME/.bash_history; HISTSIZE=100; HISTCONTROL=ignorespace\n",
                    ),
                    "echo old\n",
                    "claude -r OTHER",
                )
            };
            std::fs::write(&history, old).expect("history");
            std::fs::write(&rc.0, rc.1).expect("rc");

            // Claude's stand-in: another window's shell exits mid-session and
            // appends its own line to the shared history file.
            let running = format!(
                "printf '%s\\n' {} >> {}",
                sh_quote(other),
                sh_quote(history.to_str().expect("utf-8"))
            );
            let launch = root.join("launch");
            let home_env = ShellHome {
                home: root.to_str().expect("utf-8").into(),
                zdotdir: None,
                env_file: None,
            };
            let startup = startup_for(
                path.to_str().expect("utf-8"),
                &launch,
                &home_env,
                "repo:wt",
                "sess-1",
                &running,
                "claude -r 'MINE'",
            )
            .expect("a known shell");
            std::fs::create_dir(&launch).expect("launch dir");
            for (file, contents) in &startup.files {
                std::fs::write(file, contents).expect("startup file");
            }

            let mut child = Command::new("/bin/sh")
                .arg("-c")
                .arg(&startup.command)
                .env_clear()
                .env("HOME", root)
                .env("PATH", format!("{}:/usr/bin:/bin", bin.display()))
                .env("TMUX_TMPDIR", root)
                .stdin(Stdio::piped())
                .stdout(Stdio::piped())
                .stderr(Stdio::null())
                .spawn()
                .expect("the shell starts");
            // Leading space: the query itself stays out of the history.
            child
                .stdin
                .take()
                .expect("stdin")
                .write_all(b" fc -ln 1\n exit\n")
                .expect("commands");
            let out = child.wait_with_output().expect("the shell exits");
            let listed = String::from_utf8_lossy(&out.stdout);
            let entries: Vec<&str> = listed
                .lines()
                .map(str::trim)
                .filter(|l| !l.is_empty())
                .collect();
            assert_eq!(
                entries.last(),
                Some(&"claude -r 'MINE'"),
                "{shell}: the up arrow would not find this window's line first: {entries:?}"
            );
        }
    }

    /// Every generated file removes itself once the shell has it, so a session
    /// left open for a week does not leave one behind.
    #[test]
    fn a_generated_startup_file_sweeps_itself_up() {
        let dir = Path::new("/tmp/launch");
        for shell in ["/usr/bin/zsh", "/bin/bash", "/bin/sh"] {
            let startup = startup_for(shell, dir, &home(), "repo:wt", "sess-1", "claude", "claude")
                .expect("a known shell");
            let last = &startup.files.last().expect("a file").1;
            assert!(
                last.contains("rm -rf '/tmp/launch'"),
                "{shell} leaves its startup file behind: {last:?}"
            );
        }
    }

    /// An unknown shell is not a failure — the line is typed into a plain
    /// shell instead, which needs no hook at all.
    #[test]
    fn an_unknown_shell_falls_back_to_typing() {
        let call = |shell| {
            startup_for(
                shell,
                Path::new("/tmp/l"),
                &home(),
                "repo:wt",
                "sess-1",
                "claude",
                "claude",
            )
        };
        assert!(call("/usr/bin/fish").is_none());
        assert!(call("/usr/bin/nu").is_none());
    }

    /// The stamp goes in ahead of the command, from inside the window: the
    /// shell starts Claude on its own, so a stamp sent after `new-window`
    /// returns can lose the race to Claude's first hook.
    #[test]
    fn the_startup_file_stamps_before_it_launches() {
        let tail = startup_tail("repo:wt", "sess-1", "claude -n 'repo:wt'");
        let stamp = tail.find("@claude_birth_name").expect("a stamp");
        let monitor = tail.find("set -m").expect("job control");
        let launch = tail.find("claude -n").expect("the command");
        assert!(
            stamp < monitor && monitor < launch,
            "out of order: {tail:?}"
        );
        assert!(tail.contains("@claude_birth_name 'repo:wt'"));
    }
}
