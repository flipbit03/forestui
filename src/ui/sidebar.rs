//! The repository / worktree tree on the left.

use crate::app::{App, Focus, HitTarget, SidebarRow};
use crate::theme;
use ratatui::Frame;
use ratatui::layout::{Constraint, Layout, Rect};
use ratatui::style::Style;
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, Borders, List, ListItem, ListState, Paragraph};

/// A sidebar row wider than the sidebar, hovered: the full line and where to
/// paint it. Returned by [`draw`] and rendered by the caller *after* the
/// detail pane, so the revealed text wins the cells it spills onto.
pub struct HoverReveal {
    pub rect: Rect,
    pub line: Line<'static>,
}

pub fn draw(frame: &mut Frame, app: &mut App, area: Rect) -> Option<HoverReveal> {
    // `#sidebar-header-box { height: 3; padding: 1 0 0 0; border-bottom: solid }`
    // — a blank row, the centred status, then the rule that closes the box.
    let [header_area, tree_area] =
        Layout::vertical([Constraint::Length(3), Constraint::Min(0)]).areas(area);

    // `#sidebar { border-right: solid }` runs the sidebar's whole height, header
    // box included, so it is drawn over `area` rather than just the tree.
    // Always the resting border colour: `#sidebar { border-right: solid $border }`
    // had no focus rule, and focus is already legible from the cursor row, which
    // is the thing that actually moves.
    // Lit while the pointer rests on it or drags it, so the divider reads
    // as something to grab (issue #74 R13.4).
    let divider = if app.divider_drag || app.hovered == Some(HitTarget::Divider) {
        theme::accent()
    } else {
        theme::border()
    };
    let block = Block::default()
        .borders(Borders::RIGHT)
        .border_style(divider);
    let inner = block.inner(tree_area);
    let status_area = block.inner(header_area);
    frame.render_widget(block, area);

    draw_gh_status(frame, app, status_area);

    if app.rows.is_empty() {
        let lines = vec![
            Line::from(Span::styled(
                "No repositories or workspaces",
                theme::muted(),
            )),
            Line::from(Span::styled("Press [a] to add one", theme::muted())),
        ];
        frame.render_widget(Paragraph::new(lines), inner);
        return None;
    }

    let hovered = match app.hovered {
        Some(HitTarget::SidebarRow(index)) | Some(HitTarget::SidebarToggle(index)) => Some(index),
        _ => None,
    };
    let icons: Vec<Option<Icon>> = app.rows.iter().map(|row| row_icon(app, row)).collect();
    let items: Vec<ListItem> = app
        .rows
        .iter()
        .zip(&icons)
        .enumerate()
        .map(|(index, (row, icon))| row_to_item(row, *icon, hovered == Some(index)))
        .collect();
    let mut state = ListState::default();
    state.select(Some(app.sidebar_index));

    let highlight = if app.focus == Focus::Sidebar {
        theme::cursor()
    } else {
        theme::cursor_unfocused()
    };
    frame.render_stateful_widget(
        List::new(items).highlight_style(highlight),
        inner,
        &mut state,
    );

    // The list decides its own scroll offset during render, so the clickable
    // rows can only be worked out afterwards.
    let offset = state.offset();
    for screen_row in 0..inner.height {
        let index = offset + screen_row as usize;
        if index >= app.rows.len() {
            break;
        }
        app.push_hit(
            Rect {
                x: inner.x,
                y: inner.y + screen_row,
                width: inner.width,
                height: 1,
            },
            HitTarget::SidebarRow(index),
        );
        // The twisty is pushed after the row so it wins the click: folding a
        // repository or workspace away must not also select it. Two cells
        // wide, matching the glyph and the space after it, and indented with
        // its row.
        if let Some(indent) = app.rows.get(index).and_then(twisty_column) {
            let x = inner.x.saturating_add(indent);
            if x < inner.right() {
                app.push_hit(
                    Rect {
                        x,
                        y: inner.y + screen_row,
                        width: TWISTY_WIDTH.min(inner.right() - x),
                        height: 1,
                    },
                    HitTarget::SidebarToggle(index),
                );
            }
        }
    }

    // A hovered row that does not fit reveals itself in full: its line is
    // repainted from the same left edge, spilling over the divider onto the
    // detail pane. Mouse-only by design — keyboard users see the same names
    // in the detail pane header when they select the row.
    let index = hovered?;
    let row = app.rows.get(index)?;
    let screen_row = index.checked_sub(offset)?;
    if screen_row >= inner.height as usize {
        return None;
    }
    let line = row_line(row, icons.get(index).copied().flatten());
    if line.width() <= inner.width as usize {
        return None;
    }
    // The reveal is a boxed tooltip: a bordered, elevated panel centred on
    // the hovered row, so the spilled text is unmistakably an overlay rather
    // than words leaking into the detail pane. Three rows tall, which is why
    // it clamps inside the body — at the tree's last row the box shifts up a
    // row instead of drawing its bottom border over the footer.
    if area.height < 3 {
        return None;
    }
    // The left border claims column 0 instead of pushing the text right:
    // every row shape spends that cell on a one-column glyph (the tree
    // angle, the twisty, padding), so the border chomps it and the name
    // keeps its columns — hovering must never make the text jump.
    let mut spans = line.spans;
    if let Some(first) = spans.first_mut() {
        let mut chars = first.content.chars();
        chars.next();
        *first = Span::styled(chars.as_str().to_string(), first.style);
    }
    let line = Line::from(spans);
    let width = (line.width() as u16).saturating_add(2);
    let right_edge = frame.area().right();
    let y = (inner.y + screen_row as u16)
        .saturating_sub(1)
        .clamp(area.y, area.bottom().saturating_sub(3));
    Some(HoverReveal {
        rect: Rect {
            x: inner.x,
            y,
            width: width.min(right_edge.saturating_sub(inner.x)),
            height: 3,
        },
        line,
    })
}

/// Paint a [`HoverReveal`]: the full row in a bordered box, over whatever the
/// panes drew there.
pub fn draw_hover_reveal(frame: &mut Frame, reveal: HoverReveal) {
    let block = Block::default()
        .borders(Borders::ALL)
        .border_style(theme::border())
        .style(Style::default().bg(theme::active().bg_elevated));
    let text_area = block.inner(reveal.rect);
    frame.render_widget(block, reveal.rect);
    frame.render_widget(Paragraph::new(reveal.line), text_area);
}

/// Cells the `▾`/`▸` twisty and its trailing space occupy.
const TWISTY_WIDTH: u16 = 2;

/// Columns one tree level indents its rows by (issue #74 R13.1).
const INDENT: u16 = 2;

/// What a workspace row draws after its twisty (issue #74 R13.1). Two columns
/// wide by `unicode-width`. Only ever drawn here — never sent to tmux.
pub const WORKSPACE_MARK: &str = "📁";

/// Where a row's fold twisty starts, for a row that has one.
fn twisty_column(row: &SidebarRow) -> Option<u16> {
    match row {
        SidebarRow::Repository {
            has_worktrees: true,
            depth,
            ..
        } => Some(u16::from(*depth) * INDENT),
        SidebarRow::Workspace {
            has_repositories: true,
            ..
        } => Some(0),
        _ => None,
    }
}

/// The blank a row at `depth` starts with.
fn indent(depth: u8) -> String {
    " ".repeat(usize::from(depth) * usize::from(INDENT))
}

/// `▼`/`▶`, the glyphs the Textual tree used — not the smaller `▾`/`▸`,
/// which read as a different control beside them. A row with nothing to
/// fold gets a blank of the same width, so every name still starts in the
/// same column.
fn twisty(foldable: bool, collapsed: bool) -> &'static str {
    match (foldable, collapsed) {
        (false, _) => "  ",
        (true, false) => "▼ ",
        (true, true) => "▶ ",
    }
}

fn draw_gh_status(frame: &mut Frame, app: &App, area: Rect) {
    let style = match app.gh_status.as_str() {
        s if s.starts_with("ok") => Style::default().fg(theme::active().success),
        "unauth'd" => Style::default().fg(theme::active().warning),
        _ => Style::default().fg(theme::active().text_muted),
    };
    let text = format!("gh cli: {}", app.gh_status);
    let padding = (area.width as usize).saturating_sub(text.chars().count()) / 2;
    frame.render_widget(
        Paragraph::new(vec![
            Line::default(),
            Line::from(vec![
                Span::raw(" ".repeat(padding)),
                Span::styled(text, style),
            ]),
            // The box's `border-bottom`, drawn across the sidebar and its divider
            // so the two borders meet rather than leaving a notch.
            Line::from(Span::styled(
                "─".repeat(area.width as usize),
                theme::border(),
            )),
        ])
        .style(Style::default().bg(theme::active().bg_elevated)),
        area,
    );
}

/// An agent indicator and the glyph to draw it with.
type Icon = (crate::agent_status::Indicator, &'static str);

/// The agent state a row shows: the sessions running in that worktree, or in
/// the repository's own checkout — plus, while a repository is folded shut,
/// everything under it, so a collapsed tree still says when something inside
/// needs the user. Several different states rotate, in step with the outer
/// title (`App::agent_glyph_for_rows`).
fn row_icon(app: &App, row: &SidebarRow) -> Option<Icon> {
    match row {
        SidebarRow::Repository { id, collapsed, .. } => {
            let mut ids = vec![*id];
            if *collapsed && let Some(repo) = app.state.repositories().iter().find(|r| r.id == *id)
            {
                ids.extend(repo.worktrees.iter().map(|w| w.id));
            }
            app.agent_glyph_for_rows(&ids)
        }
        // A workspace owns every session in its tree (issue #74 R7), folded
        // or not, so its own id already summarizes all of them.
        SidebarRow::Worktree { id, .. } | SidebarRow::Workspace { id, .. } => {
            app.agent_glyph_for_rows(&[*id])
        }
        _ => None,
    }
}

fn icon_spans(icon: Option<Icon>) -> Vec<Span<'static>> {
    match icon {
        Some((indicator, glyph)) => vec![
            Span::styled(glyph.to_string(), theme::agent(indicator)),
            Span::raw(" "),
        ],
        None => Vec::new(),
    }
}

fn row_to_item(row: &SidebarRow, icon: Option<Icon>, hovered: bool) -> ListItem<'static> {
    // `ListItem`'s own style paints the whole row, so hover reads as a band
    // across the sidebar exactly as Textual's `ListItem:hover` did.
    let item = ListItem::new(row_line(row, icon));
    if hovered {
        item.style(Style::default().bg(theme::active().bg_hover))
    } else {
        item
    }
}

/// One sidebar row as its full, unclipped line. The list clips this at the
/// divider; the hover reveal draws it whole — both must come from here or the
/// revealed text could disagree with the row it replaces.
fn row_line(row: &SidebarRow, icon: Option<Icon>) -> Line<'static> {
    match row {
        SidebarRow::Repository {
            name,
            has_worktrees,
            collapsed,
            depth,
            ..
        } => {
            let lead = format!("{}{}", indent(*depth), twisty(*has_worktrees, *collapsed));
            let mut spans = vec![Span::styled(lead, theme::muted())];
            spans.extend(icon_spans(icon));
            spans.push(Span::styled(name.clone(), theme::title()));
            Line::from(spans)
        }
        SidebarRow::Workspace {
            name,
            has_repositories,
            collapsed,
            ..
        } => {
            let mut spans = vec![
                Span::styled(twisty(*has_repositories, *collapsed), theme::muted()),
                Span::styled(format!("{WORKSPACE_MARK} "), theme::muted()),
            ];
            spans.extend(icon_spans(icon));
            spans.push(Span::styled(name.clone(), theme::title()));
            Line::from(spans)
        }
        SidebarRow::Worktree {
            name,
            branch,
            is_last,
            depth,
            ..
        } => {
            let connector = if *is_last { "└─" } else { "├─" };
            let mut spans = vec![Span::styled(
                format!("{}{connector} ", indent(*depth)),
                theme::primary(),
            )];
            spans.extend(icon_spans(icon));
            spans.push(Span::styled(name.clone(), theme::primary()));
            if let Some(branch) = branch {
                spans.push(Span::styled(format!(" [{branch}]"), theme::accent()));
            }
            Line::from(spans)
        }
        SidebarRow::ArchivedHeader => {
            Line::from(Span::styled(" Archived", theme::section_header()))
        }
        SidebarRow::ArchivedWorktree {
            name, repo_name, ..
        } => Line::from(Span::styled(
            format!("   {name} ({repo_name})"),
            theme::muted(),
        )),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use uuid::Uuid;

    #[test]
    fn worktree_rows_show_a_branch_that_differs() {
        let row = SidebarRow::Worktree {
            repo_id: Uuid::new_v4(),
            id: Uuid::new_v4(),
            name: "wt-two".into(),
            branch: Some("release-2".into()),
            is_last: true,
            depth: 0,
        };
        let rendered = format!("{:?}", row_to_item(&row, None, false));
        // The Textual build lost this to console-markup parsing; assert it survives.
        assert!(rendered.contains("release-2"));
        assert!(rendered.contains("wt-two"));
    }

    /// The common case: the branch is the name with the prefix, and repeating it
    /// only costs the columns the name needs.
    #[test]
    fn worktree_rows_omit_a_branch_that_only_repeats_the_name() {
        let row = SidebarRow::Worktree {
            repo_id: Uuid::new_v4(),
            id: Uuid::new_v4(),
            name: "wt-two".into(),
            branch: None,
            is_last: true,
            depth: 0,
        };
        let rendered: String = row_line(&row, None)
            .spans
            .iter()
            .map(|span| span.content.as_ref())
            .collect();
        assert!(rendered.contains("wt-two"));
        assert!(!rendered.contains('['));
    }

    /// The agent icon sits between the tree angle and the name, in the
    /// indicator's colour — the same place the tab puts it.
    #[test]
    fn an_agent_icon_leads_the_name() {
        let row = SidebarRow::Worktree {
            repo_id: Uuid::new_v4(),
            id: Uuid::new_v4(),
            name: "wt-two".into(),
            branch: None,
            is_last: false,
            depth: 0,
        };
        let line = row_line(
            &row,
            Some((crate::agent_status::Indicator::Permission, "!")),
        );
        let text: String = line.spans.iter().map(|s| s.content.as_ref()).collect();
        assert_eq!(text, "├─ ! wt-two");
        let icon = line.spans.iter().find(|s| s.content == "!").unwrap();
        assert_eq!(
            icon.style,
            theme::agent(crate::agent_status::Indicator::Permission)
        );
    }
}
