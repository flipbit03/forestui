//! What the detail pane contains, independent of how it is drawn.
//!
//! This is the single source of truth for the pane. [`content`] walks the
//! current selection and produces the full sequence of nodes — headers, text,
//! cards, and every focusable control in order — and *both* consumers derive
//! from it: `App::detail_items` collects the focusable items for key handling,
//! and `ui/detail.rs` renders the nodes one by one, claiming a slot per
//! control as it goes. The two used to be written out twice, one list in each
//! file, with a comment demanding they be kept in the same order by hand;
//! deriving them from one walk makes that drift impossible rather than merely
//! tested against.

use super::App;
use crate::agent_status::Indicator;
use crate::models::{CustomClaudeButton, Speaker};
use crate::services::live_state;
use crate::theme;
use ratatui::style::Style;

/// An actionable control in the detail pane — what a button
/// would be if immediate mode had widgets.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Action {
    Sync,
    AddWorktree,
    Editor,
    Terminal,
    Files,
    ClaudeNew,
    ClaudeYolo,
    /// With the button itself: the list may change under the pane.
    ClaudeCustom(CustomClaudeButton),
    ResumeSession(usize),
    ResumeYolo(usize),
    ResumeCustom {
        button: CustomClaudeButton,
        session: usize,
    },
    /// Switch to the tab a live session runs in. The window is carried, not
    /// looked up again: what was drawn is what the click acts on.
    GoToTab {
        session: usize,
        window_id: String,
    },
    /// The placeholder where a session live elsewhere would have its launch
    /// controls. Always drawn disabled: there is nowhere to go and nothing
    /// safe to start.
    LiveElsewhere(usize),
    RenameSession(usize),
    TogglePinSession(usize),
    DeleteSession(usize),
    RefreshIssues,
    CreateFromIssue(usize),
    RemoveRepository,
    RemoveWorkspace,
    Archive,
    Unarchive,
    Delete,
}

impl Action {
    /// Which session card the action belongs to, if any.
    pub fn session(&self) -> Option<usize> {
        match self {
            Self::ResumeSession(index)
            | Self::ResumeYolo(index)
            | Self::ResumeCustom { session: index, .. }
            | Self::GoToTab { session: index, .. }
            | Self::LiveElsewhere(index)
            | Self::RenameSession(index)
            | Self::TogglePinSession(index)
            | Self::DeleteSession(index) => Some(*index),
            _ => None,
        }
    }

    /// The same action on another session card.
    pub fn with_session(mut self, card: usize) -> Self {
        match &mut self {
            Self::ResumeSession(index)
            | Self::ResumeYolo(index)
            | Self::ResumeCustom { session: index, .. }
            | Self::GoToTab { session: index, .. }
            | Self::LiveElsewhere(index)
            | Self::RenameSession(index)
            | Self::TogglePinSession(index)
            | Self::DeleteSession(index) => *index = card,
            _ => {}
        }
        self
    }
}

/// An editable field in the detail pane.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Field {
    WorktreeName,
    BranchName,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DetailItem {
    Action(Action),
    Field(Field),
}

/// One boxed control inside a [`DetailNode::Controls`] row.
#[derive(Debug, Clone)]
pub struct ControlSpec {
    /// What activating this control means — also its entry in `detail_items`.
    pub item: DetailItem,
    pub label: String,
    pub variant: theme::Variant,
    /// A control that cannot run still occupies its slot, so the layout and
    /// the item indices never shift.
    pub enabled: bool,
}

impl ControlSpec {
    fn new(action: Action, label: impl Into<String>, variant: theme::Variant) -> Self {
        Self {
            item: DetailItem::Action(action),
            label: label.into(),
            variant,
            enabled: true,
        }
    }

    fn disabled(action: Action, label: impl Into<String>) -> Self {
        Self {
            enabled: false,
            ..Self::new(action, label, theme::Variant::Normal)
        }
    }
}

/// The header line the issues section shares with its refresh control.
pub const ISSUES_HEADER: &str = "MY OPEN GITHUB ISSUES";

/// One piece of the pane, in rendering order.
#[derive(Debug, Clone)]
pub enum DetailNode {
    /// Section header, with an unconditional blank row above it.
    Section(&'static str),
    Text {
        text: String,
        style: Style,
    },
    Blank,
    /// The horizontal rule between major sections, with its margin row above.
    Rule,
    /// A path in the elevated box that hugs its content.
    PathBox {
        path: String,
        style: Style,
    },
    /// Open a card; nodes until [`DetailNode::CardEnd`] land inside it.
    CardStart {
        padded: bool,
    },
    CardEnd,
    /// A row of boxed controls. `lead` is non-clickable text sharing the line.
    Controls {
        lead: Option<(String, Style)>,
        controls: Vec<ControlSpec>,
    },
    /// A session card's body: a column of text lines on the left and stacked
    /// button rows floating on the right, sharing the same screen rows. A
    /// full-width button band cost three rows that held nothing but buttons
    /// and read as a divider; here the text and the buttons interleave, and
    /// the renderer clips the text so the two never collide.
    CardBody {
        left: Vec<Vec<(String, Style)>>,
        rows: Vec<Vec<ControlSpec>>,
    },
    /// A rename field, rendered from the app's live input for `field`.
    Field {
        field: Field,
        label: &'static str,
    },
    /// The issues header with its inline refresh control, whose glyph doubles
    /// as the loading spinner.
    IssuesHeader {
        glyph: char,
    },
}

/// The full pane for the current selection. Empty when nothing is selected,
/// which is what the renderer shows the empty state for.
pub fn content(app: &App) -> Vec<DetailNode> {
    let mut nodes = Vec::new();
    if app.state.selection.is_worktree() {
        worktree(&mut nodes, app);
    } else if app.state.selection.is_repository() {
        repository(&mut nodes, app);
    } else if app.state.selection.is_workspace() {
        workspace(&mut nodes, app);
    }
    nodes
}

/// The focusable items a node sequence contains, in order. Test-only: the
/// running app consumes [`drawn`] via the `App::pane.drawn` snapshot.
#[cfg(test)]
pub fn items(nodes: &[DetailNode]) -> Vec<DetailItem> {
    drawn(nodes).into_iter().map(|(item, _)| item).collect()
}

/// [`items`] paired with whether each control can actually run. This is what
/// the renderer snapshots onto `App::pane.drawn`: activation resolves against
/// the frame the user saw, and a disabled control must not fire at all.
pub fn drawn(nodes: &[DetailNode]) -> Vec<(DetailItem, bool)> {
    let mut items = Vec::new();
    for node in nodes {
        match node {
            DetailNode::Controls { controls, .. } => {
                items.extend(
                    controls
                        .iter()
                        .map(|control| (control.item.clone(), control.enabled)),
                );
            }
            DetailNode::CardBody { rows, .. } => {
                for row in rows {
                    items.extend(
                        row.iter()
                            .map(|control| (control.item.clone(), control.enabled)),
                    );
                }
            }
            DetailNode::Field { field, .. } => items.push((DetailItem::Field(*field), true)),
            DetailNode::IssuesHeader { .. } => {
                items.push((DetailItem::Action(Action::RefreshIssues), true));
            }
            _ => {}
        }
    }
    items
}

fn text(nodes: &mut Vec<DetailNode>, text: impl Into<String>, style: Style) {
    nodes.push(DetailNode::Text {
        text: text.into(),
        style,
    });
}

fn controls(nodes: &mut Vec<DetailNode>, controls: Vec<ControlSpec>) {
    nodes.push(DetailNode::Controls {
        lead: None,
        controls,
    });
}

// --------------------------------------------------------------------- panes

fn repository(nodes: &mut Vec<DetailNode>, app: &App) {
    let repository = app.state.selected_repository();
    let name = repository.map(|r| r.name.as_str()).unwrap_or_default();
    let path = repository
        .map(|r| r.source_path.as_str())
        .unwrap_or_default();
    // A repository inside a workspace (issue #74 R5): a full repository that
    // says where it lives and has no removal of its own.
    let workspace = repository.and_then(|r| app.state.workspace_of(r));

    nodes.push(DetailNode::Section("MAIN REPOSITORY"));
    text(nodes, format!("Repository: {name}"), theme::title());
    if let Some(workspace) = workspace {
        text(
            nodes,
            format!("Workspace:  {}", workspace.name),
            theme::secondary(),
        );
    }
    if let Some(branch) = &app.meta.branch {
        text(nodes, format!("Branch:     {branch}"), theme::accent());
    }
    commit_line(nodes, app);

    controls(
        nodes,
        vec![
            sync_control(app, false),
            ControlSpec::new(Action::AddWorktree, "Add Worktree", theme::Variant::Normal),
        ],
    );

    nodes.push(DetailNode::Rule);
    nodes.push(DetailNode::Section("LOCATION"));
    nodes.push(DetailNode::PathBox {
        path: path.to_string(),
        style: theme::secondary(),
    });

    nodes.push(DetailNode::Rule);
    open_in(nodes);
    nodes.push(DetailNode::Rule);
    claude(nodes, app);
    sessions(nodes, app);

    nodes.push(DetailNode::Rule);
    issues(nodes, app);

    if workspace.is_none() {
        nodes.push(DetailNode::Rule);
        nodes.push(DetailNode::Section("MANAGE"));
        controls(
            nodes,
            vec![ControlSpec::new(
                Action::RemoveRepository,
                "Remove Repository",
                theme::Variant::Destructive,
            )],
        );
    }
    bottom_padding(nodes);
}

/// The Claude half of the repository pane on a plain folder (issue #74 R6):
/// no branch, Git Pull, worktrees, rename or issues. New sessions and Open in
/// run in the workspace's own folder; its sessions are its whole tree's.
fn workspace(nodes: &mut Vec<DetailNode>, app: &App) {
    let Some(workspace) = app.state.selected_workspace() else {
        return;
    };
    nodes.push(DetailNode::Section("WORKSPACE"));
    text(
        nodes,
        format!("Workspace: {}", workspace.name),
        theme::title(),
    );
    let count = match app.workspace_children.get(&workspace.id) {
        Some(children) => super::workspaces::count_line(children.len()),
        None => "Scanning…".to_string(),
    };
    text(nodes, count, theme::secondary());

    nodes.push(DetailNode::Rule);
    nodes.push(DetailNode::Section("LOCATION"));
    nodes.push(DetailNode::PathBox {
        path: workspace.path.clone(),
        style: theme::secondary(),
    });

    nodes.push(DetailNode::Rule);
    open_in(nodes);
    nodes.push(DetailNode::Rule);
    claude(nodes, app);
    sessions(nodes, app);

    nodes.push(DetailNode::Rule);
    nodes.push(DetailNode::Section("MANAGE"));
    controls(
        nodes,
        vec![ControlSpec::new(
            Action::RemoveWorkspace,
            "Remove Workspace",
            theme::Variant::Destructive,
        )],
    );
    bottom_padding(nodes);
}

/// A resting line under the pane's last control — its bottom padding. Without
/// it, a fully scrolled pane presses the final button straight against the
/// footer bar.
fn bottom_padding(nodes: &mut Vec<DetailNode>) {
    nodes.push(DetailNode::Blank);
}

fn worktree(nodes: &mut Vec<DetailNode>, app: &App) {
    // Read defensively: a selection can briefly outlive the worktree it points
    // at, and the sequence of focusable items must not change when it does.
    let selected = app.state.selected_worktree();
    let repository = selected
        .map(|(repo, _)| repo.name.as_str())
        .unwrap_or_default();
    let name = selected.map(|(_, w)| w.name.as_str()).unwrap_or_default();
    let branch = selected.map(|(_, w)| w.branch.as_str()).unwrap_or_default();
    let archived = selected.map(|(_, w)| w.is_archived).unwrap_or(false);
    let deleting = selected
        .map(|(_, w)| app.worktrees.is_removing(&w.id))
        .unwrap_or(false);

    nodes.push(DetailNode::Section("WORKTREE"));
    text(nodes, format!("Repository: {repository}"), theme::title());
    text(nodes, format!("Worktree:   {name}"), theme::primary());
    text(nodes, format!("Branch:     {branch}"), theme::accent());
    if !app.meta.path_exists {
        text(
            nodes,
            "⚠ MISSING:   directory no longer exists on disk",
            theme::destructive(),
        );
    }
    if let Some(base) = selected.and_then(|(_, w)| w.base_branch.as_deref()) {
        let mut line = format!("Based on:   {base}");
        if let Some(reference) = selected.and_then(|(_, w)| w.created_from_ref.as_deref()) {
            line.push_str(&format!(" ({reference})"));
        }
        text(nodes, line, theme::muted());
    }
    commit_line(nodes, app);

    controls(nodes, vec![sync_control(app, !app.meta.path_exists)]);

    nodes.push(DetailNode::Rule);
    nodes.push(DetailNode::Section("LOCATION"));
    if app.meta.path_exists {
        nodes.push(DetailNode::PathBox {
            path: app.meta.path.clone(),
            style: theme::secondary(),
        });
    } else {
        nodes.push(DetailNode::PathBox {
            path: format!("{}  (missing)", app.meta.path),
            style: theme::destructive(),
        });
    }

    nodes.push(DetailNode::Rule);
    open_in(nodes);
    nodes.push(DetailNode::Rule);
    claude(nodes, app);
    sessions(nodes, app);

    nodes.push(DetailNode::Rule);
    nodes.push(DetailNode::Section("RENAME"));
    nodes.push(DetailNode::Field {
        field: Field::WorktreeName,
        label: "Worktree name",
    });
    nodes.push(DetailNode::Field {
        field: Field::BranchName,
        label: "Branch name",
    });

    nodes.push(DetailNode::Rule);
    nodes.push(DetailNode::Section("MANAGE"));
    controls(
        nodes,
        vec![
            if archived {
                ControlSpec::new(Action::Unarchive, "Unarchive", theme::Variant::Normal)
            } else {
                ControlSpec::new(Action::Archive, "Archive", theme::Variant::Normal)
            },
            if deleting {
                ControlSpec::disabled(Action::Delete, "Deleting…")
            } else {
                ControlSpec::new(Action::Delete, "Delete", theme::Variant::Destructive)
            },
        ],
    );
    bottom_padding(nodes);
}

// ------------------------------------------------------------------ sections

fn commit_line(nodes: &mut Vec<DetailNode>, app: &App) {
    let Some(hash) = &app.meta.commit_hash else {
        return;
    };
    let mut line = format!("Commit:     {hash}");
    if let Some(when) = app.meta.commit_time {
        line.push_str(&format!(" ({})", crate::util::naturaltime(when)));
    }
    text(nodes, line, theme::muted());
}

/// The `↓ Git Pull` control. Disabled when there is no remote to pull from, or
/// — for worktrees — when the directory is gone.
///
/// Not `⟳` (U+27F3), the obvious glyph: it is a poor choice for a terminal. No
/// monospace font checked here carries it — not DejaVu Sans Mono, Liberation
/// Mono, Noto Mono, Ubuntu Mono, nor the JetBrains Mono the screenshot tooling
/// embeds — so it lands as a `.notdef` box wherever the terminal has no font
/// fallback to lean on. `↓` is in every one of them, is single-width rather than
/// ambiguous, and says the same thing more plainly: a pull brings work down.
fn sync_control(app: &App, missing_directory: bool) -> ControlSpec {
    if missing_directory {
        ControlSpec::disabled(Action::Sync, "↓ Git Pull (Directory missing)")
    } else if app.meta.has_remote {
        ControlSpec::new(Action::Sync, "↓ Git Pull", theme::Variant::Normal)
    } else {
        ControlSpec::disabled(Action::Sync, "↓ Git Pull (No remote)")
    }
}

fn open_in(nodes: &mut Vec<DetailNode>) {
    nodes.push(DetailNode::Section("OPEN IN"));
    controls(
        nodes,
        vec![
            ControlSpec::new(Action::Editor, "Editor", theme::Variant::Normal),
            ControlSpec::new(Action::Terminal, "Terminal", theme::Variant::Normal),
            ControlSpec::new(Action::Files, "Files", theme::Variant::Normal),
        ],
    );
}

/// One launch vocabulary everywhere: the CLAUDE section and every session
/// card offer the same buttons under the same names in the same accent —
/// `Claude`, `YOLO`, then the user's own. The section header already says
/// these start something; "New Session" restated it on every button.
fn claude(nodes: &mut Vec<DetailNode>, app: &App) {
    nodes.push(DetailNode::Section("CLAUDE: NEW SESSION"));
    let mut row = vec![
        ControlSpec::new(Action::ClaudeNew, "Claude", theme::Variant::Accent),
        ControlSpec::new(Action::ClaudeYolo, "YOLO", theme::Variant::Accent),
    ];
    row.extend(custom_controls(app, Action::ClaudeCustom));
    controls(nodes, row);
}

/// The user's own Claude buttons, which follow both the new-session and the
/// resume controls. `action` maps a button to the action it fires in
/// this particular row. Accent like the built-ins beside them — YOLO-style
/// or not, the launch rows are one standardized vocabulary.
fn custom_controls<'a>(
    app: &'a App,
    action: impl Fn(CustomClaudeButton) -> Action + 'a,
) -> impl Iterator<Item = ControlSpec> + 'a {
    app.settings.custom_buttons.iter().map(move |custom| {
        ControlSpec::new(
            action(custom.clone()),
            custom.label.as_str(),
            theme::Variant::Accent,
        )
    })
}

/// Shared by the issue header and the per-session refresh indicator.
const SPINNER: [char; 4] = ['|', '/', '-', '\\'];

fn sessions(nodes: &mut Vec<DetailNode>, app: &App) {
    nodes.push(DetailNode::Section("CLAUDE: RECENT SESSIONS"));
    let Some(list) = app.sessions.as_deref() else {
        text(nodes, "Loading...", theme::muted());
        return;
    };
    if list.is_empty() {
        text(nodes, "No sessions found", theme::muted());
        return;
    }
    let path = app.state.selected_path().unwrap_or_default();
    // Every card is spaced away from what precedes it — the header included.
    for (index, session) in list.iter().enumerate() {
        let live = app.live.sessions.get(&session.id);
        let pinned = app.state.is_pinned(&path, &session.id);
        nodes.push(DetailNode::Blank);
        // Unpadded: the card's own top and bottom blanks cost two rows per
        // session, and with five cards on screen that is ten rows of nothing.
        // The name carries the separation instead, where it does some work.
        nodes.push(DetailNode::CardStart { padded: false });

        // The left column, top to bottom: title, a blank, the turns, a blank,
        // the branch, the meta. The buttons float to its right, sharing these
        // rows — a full-width button band cost three rows that held nothing
        // but buttons and read as a divider through the card.
        let mut left: Vec<Vec<(String, Style)>> = Vec::new();

        // The title line carries everything that identifies the card: the pin
        // marker, the name, and the live badge — there is horizontal room to
        // spare, and a badge on its own line repeated the name for nothing.
        // `◆`, not `★`: the star is missing from JetBrains Mono and friends —
        // the same tofu problem that retired `⟳` — while the diamond is in
        // every monospace font the sync control's comment lists.
        let mut title_line: Vec<(String, Style)> = Vec::new();
        if pinned {
            title_line.push(("◆ ".to_string(), theme::accent()));
        }
        title_line.push((crate::util::truncate(&session.title, 60), theme::primary()));
        // On a workspace pane, where the session was started, when that is
        // not the workspace root (issue #74 D15) — and whether it still exists.
        let subdir = app.session_subdir(session);
        let home_missing = subdir.is_some() && app.missing_homes.contains(&session.id);
        if let Some(subdir) = subdir {
            title_line.push((format!("  in {subdir}"), theme::muted()));
            if home_missing {
                title_line.push((" (directory missing)".to_string(), theme::destructive()));
            }
        }
        // A map hit means a claude process is running this session right now —
        // a window whose Claude exited never enters the map, because that
        // session is free again (see `services/live.rs`).
        if let Some(live) = live {
            match &live.place {
                crate::services::live::LivePlace::Window { window_name, .. } => {
                    title_line.push((" · ".to_string(), theme::muted()));
                    if live.suspended {
                        // Stopped with Ctrl-Z: still this session's process,
                        // and `fg` in its tab continues it.
                        title_line.push(("● Suspended (Ctrl-Z)".to_string(), theme::warning()));
                    } else {
                        // The window name and the session name are one string
                        // by design, so it is only worth printing when the two
                        // actually differ — a `:2`-uniquified window, or an
                        // unnamed session whose title is its first prompt
                        // while the window carries forestui's name.
                        let place = if window_name == &session.title {
                            String::new()
                        } else {
                            format!(" in {}", crate::util::truncate(window_name, 25))
                        };
                        title_line.push((format!("● live{place}"), theme::accent()));
                    }
                }
                // Somewhere forestui will not take the user. The launch row
                // says "Live elsewhere"; the title need not repeat it.
                crate::services::live::LivePlace::Elsewhere { .. } => {}
            }
            // What the agent is doing, in the same glyph the tab shows. A
            // stopped process is doing nothing, whatever it last reported.
            if !live.suspended
                && let Some((indicator, glyph)) = app.agent_glyph(&session.id)
            {
                let label = match indicator {
                    Indicator::Error => live_state::error_label(&live.activity.error),
                    other => other.label(),
                };
                title_line.push((" · ".to_string(), theme::muted()));
                title_line.push((format!("{glyph} {label}"), theme::agent(indicator)));
            }
            // What runs besides the conversation itself.
            for (count, what) in [
                (live.activity.agents, "agent"),
                (live.activity.commands, "command"),
            ] {
                if count > 0 && !live.suspended {
                    let plural = if count == 1 { "" } else { "s" };
                    title_line.push((" · ".to_string(), theme::muted()));
                    title_line.push((
                        format!("{count} {what}{plural} running"),
                        theme::secondary(),
                    ));
                }
            }
        }
        left.push(title_line);
        // The name is what you scan the list for, so it gets the whitespace —
        // everything below it reads as one block of detail about that name.
        left.push(Vec::new());
        // The exchange the conversation stopped on. A turn identical to the
        // name is not worth a line of its own — that happens on an unnamed
        // session, whose name *is* its first message.
        let mut turns: Vec<_> = session
            .recent_turns
            .iter()
            .filter(|turn| turn.text != session.title)
            .collect();
        // While Claude asks for something, that is what matters: it takes the
        // last turn's place, so the card keeps its height.
        // The icon has the last word: it may know of an answer that no hook
        // has reported yet.
        let waiting = matches!(
            app.agent_glyph(&session.id),
            Some((Indicator::Permission | Indicator::Question, _))
        );
        let asked = live
            .filter(|live| waiting && !live.suspended)
            .and_then(|live| live.activity.ask.as_deref());
        if asked.is_some() {
            turns.pop();
        }
        for turn in turns {
            let style = match turn.speaker {
                Speaker::User => theme::secondary(),
                Speaker::Claude => theme::muted(),
            };
            left.push(vec![(
                format!(
                    "{} {}",
                    turn.speaker.label(),
                    crate::util::truncate(&turn.text, 60)
                ),
                style,
            )]);
        }
        if let Some(asked) = asked {
            left.push(vec![(crate::util::truncate(asked, 60), theme::warning())]);
        }
        // Exactly one blank between the conversation and the closing lines.
        left.push(Vec::new());
        // The branch and the meta must clear the button block entirely: the
        // meta carries the spend, and beside the manage row's bottom border a
        // sparse card (a one-turn session) had it clipped mid-price. Six is
        // the two stacked button rows at three rows each.
        while left.len() < 6 {
            left.push(Vec::new());
        }
        // Two Claudes running this one conversation: its histories are about
        // to diverge, which earns the loudest colour on the card — on a line
        // below the button block, the first one the full card width is free
        // for, so no number of buttons beside it can clip it.
        if let Some(live) = live
            && live.duplicated()
        {
            left.push(vec![(
                format!(
                    "● duplicate: {} Claudes are running this session",
                    live.others.len() + 1
                ),
                theme::destructive(),
            )]);
        }
        if let Some(branch) = &session.git_branch {
            left.push(vec![
                ("on branch ".to_string(), theme::muted()),
                (crate::util::truncate(branch, 40), theme::accent()),
            ]);
        }
        // A card being re-read says so on its meta line. Without it a
        // conversation that moved on while forestui was in the background just
        // sits at its old turn count and then changes with no explanation.
        let count = session.message_count;
        let msgs = if count == 1 { "msg" } else { "msgs" };
        let mut meta = if app.scans.cards.contains(&session.id) {
            format!(
                "{} refreshing • {count} {msgs}",
                SPINNER[app.spinner_index % SPINNER.len()],
            )
        } else {
            format!("{} • {count} {msgs}", session.relative_time())
        };
        // The spend rides the meta line, next to the message count it
        // explains. Old minimal transcripts carry no usage and add nothing.
        if !session.tokens.is_zero() {
            use crate::services::claude_session as service;
            meta.push_str(&format!(
                " • {} in / {} out",
                service::fmt_tokens(session.tokens.total_in()),
                service::fmt_tokens(session.tokens.output),
            ));
            if let Some(cost) = service::cost_estimate(session.model.as_deref(), session.tokens) {
                meta.push_str(&format!(" • {}", service::fmt_cost(cost)));
            }
        }
        left.push(vec![(meta, theme::muted())]);

        // Two stacked button rows floating on the right: what launches Claude
        // — or, for a live session, where it runs — on top, what manages the
        // record below. Flattened top-then-bottom they keep the item order
        // the actions always had.
        let launch = match live {
            Some(live) => live_controls(live, index),
            None => launch_controls(app, index, home_missing),
        };
        let manage = vec![
            ControlSpec::new(
                Action::RenameSession(index),
                "Rename",
                theme::Variant::Normal,
            ),
            ControlSpec::new(
                Action::TogglePinSession(index),
                if pinned { "Unpin" } else { "Pin" },
                theme::Variant::Normal,
            ),
            // Deleting a session that is open in a window would pull the
            // transcript out from under a running Claude; the control keeps
            // its slot so the row never shifts, but it cannot fire.
            if live.is_some() {
                ControlSpec::disabled(Action::DeleteSession(index), "Del")
            } else {
                ControlSpec::new(
                    Action::DeleteSession(index),
                    "Del",
                    theme::Variant::Destructive,
                )
            },
        ];
        nodes.push(DetailNode::CardBody {
            left,
            rows: vec![launch, manage],
        });
        nodes.push(DetailNode::CardEnd);
    }
}

/// The launch row of a session nobody is running.
///
/// The whole row wears the accent, YOLO-style customs included: five cards
/// of red YOLO buttons read as a wall of warnings, and the CLAUDE section
/// above already colours that choice at full strength.
fn launch_controls(app: &App, index: usize, home_missing: bool) -> Vec<ControlSpec> {
    let mut launch = vec![
        ControlSpec::new(
            Action::ResumeSession(index),
            "Claude",
            theme::Variant::Accent,
        ),
        ControlSpec::new(Action::ResumeYolo(index), "YOLO", theme::Variant::Accent),
    ];
    launch.extend(custom_controls(app, move |button| Action::ResumeCustom {
        button,
        session: index,
    }));
    // A session whose folder is gone cannot be resumed: Claude finds it by
    // that folder. The controls keep their slots.
    if home_missing {
        for control in &mut launch {
            control.enabled = false;
            control.variant = theme::Variant::Normal;
        }
    }
    launch
}

/// The launch row of a live session: where it runs, never a second Claude on
/// it. One "Go to tab" per process in a forestui window — two when the
/// session is (wrongly) running twice, labelled by the tab number the status
/// bar shows — and a disabled "Live elsewhere" when any process runs where
/// forestui will not take the user.
fn live_controls(live: &crate::services::live::LiveSession, index: usize) -> Vec<ControlSpec> {
    use crate::services::live::LivePlace;
    let copies: Vec<_> = live.copies().collect();
    // One per window: two copies in split panes of one window are one
    // place to go.
    let mut windows: Vec<(String, String)> = Vec::new();
    for copy in &copies {
        if let LivePlace::Window { window_id, .. } = &copy.place
            && !windows.iter().any(|(id, _)| id == window_id)
        {
            windows.push((window_id.clone(), copy.window_index.clone()));
        }
    }
    let several = windows.len() > 1;
    let mut row: Vec<ControlSpec> = windows
        .into_iter()
        .map(|(window_id, window_index)| {
            let label = if several && !window_index.is_empty() {
                format!("Go to tab {window_index}")
            } else {
                "Go to tab".to_string()
            };
            ControlSpec::new(
                Action::GoToTab {
                    session: index,
                    window_id,
                },
                label,
                theme::Variant::Accent,
            )
        })
        .collect();
    if copies
        .iter()
        .any(|copy| matches!(copy.place, LivePlace::Elsewhere { .. }))
    {
        row.push(ControlSpec::disabled(
            Action::LiveElsewhere(index),
            "Live elsewhere",
        ));
    }
    row
}

fn issues(nodes: &mut Vec<DetailNode>, app: &App) {
    // The refresh control rides the header line and doubles as the loading
    // spinner, so it is flat: one row, no border.
    nodes.push(DetailNode::Blank);
    nodes.push(DetailNode::IssuesHeader {
        glyph: match app.issues {
            Some(_) => '↻',
            None => SPINNER[app.spinner_index % SPINNER.len()],
        },
    });

    let Some(list) = app.issues.as_deref() else {
        text(nodes, "Loading...", theme::muted());
        return;
    };
    if list.is_empty() {
        text(nodes, "No issues found", theme::muted());
        return;
    }
    for (index, issue) in list.iter().enumerate() {
        nodes.push(DetailNode::Blank);
        nodes.push(DetailNode::CardStart { padded: true });

        let mut meta = issue.relative_time();
        let labels: Vec<&str> = issue
            .labels
            .iter()
            .take(2)
            .map(|label| label.name.as_str())
            .collect();
        if !labels.is_empty() {
            meta.push_str(&format!(" • {}", labels.join(", ")));
        }
        // The button floats beside the text instead of taking a full-width
        // band, same as the session cards: title, a blank, the meta on the
        // left; Create WT's three rows share those same lines on the right.
        nodes.push(DetailNode::CardBody {
            left: vec![
                vec![(
                    format!(
                        "#{} {}",
                        issue.number,
                        crate::util::truncate(&issue.title, 45)
                    ),
                    theme::primary(),
                )],
                Vec::new(),
                vec![(meta, theme::muted())],
            ],
            rows: vec![vec![ControlSpec::new(
                Action::CreateFromIssue(index),
                "Create WT",
                theme::Variant::Normal,
            )]],
        });
        nodes.push(DetailNode::CardEnd);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::app::test_support::{app_with_fixture, key};
    use crate::models::ClaudeSession;
    use ratatui::crossterm::event::KeyCode;

    #[tokio::test]
    async fn detail_items_differ_between_repository_and_worktree() {
        let (_dir, mut app) = app_with_fixture();
        app.sessions = Some(Vec::new());
        app.issues = Some(Vec::new());

        let repo_items = app.detail_items();
        assert!(repo_items.contains(&DetailItem::Action(Action::AddWorktree)));
        assert!(repo_items.contains(&DetailItem::Action(Action::RemoveRepository)));
        assert!(!repo_items.contains(&DetailItem::Field(Field::WorktreeName)));

        app.handle_key(key(KeyCode::Down));
        app.sessions = Some(Vec::new());
        let worktree_items = app.detail_items();
        assert!(worktree_items.contains(&DetailItem::Field(Field::WorktreeName)));
        assert!(worktree_items.contains(&DetailItem::Field(Field::BranchName)));
        assert!(worktree_items.contains(&DetailItem::Action(Action::Archive)));
        assert!(!worktree_items.contains(&DetailItem::Action(Action::AddWorktree)));
    }

    #[tokio::test]
    async fn custom_buttons_add_one_control_per_session_and_one_at_the_top() {
        let (_dir, mut app) = app_with_fixture();
        app.issues = Some(Vec::new());
        app.sessions = Some(Vec::new());
        let baseline = app.detail_items().len();

        app.settings.custom_buttons.push(CustomClaudeButton {
            label: "Opus".into(),
            prefix: "opus".into(),
            command: "claude --model opus".into(),
        });
        assert_eq!(app.detail_items().len(), baseline + 1);

        app.sessions = Some(vec![ClaudeSession {
            custom_title: None,
            id: "s1".into(),
            title: "t".into(),
            recent_turns: Vec::new(),
            last_timestamp: chrono::Utc::now(),
            message_count: 1,
            git_branch: None,
            tokens: Default::default(),
            model: None,
            cwd: None,
        }]);
        // Resume + YOLO + one per custom button + Rename + Pin + Del.
        assert_eq!(app.detail_items().len(), baseline + 1 + 6);
    }
}
