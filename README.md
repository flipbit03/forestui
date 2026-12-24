# forestui

> A terminal UI for managing Git worktrees, inspired by [forest](https://github.com/ricwo/forest) for macOS by [@ricwo](https://github.com/ricwo).

forestui brings Git worktree management to the terminal with a TUI built on
[ratatui](https://ratatui.rs), featuring deep integration with
[Claude Code](https://claude.ai/code).

![forestui screenshot](doc/screenshot_small.png)

## Features

- **Repository Management**: Add and track multiple Git repositories
- **Worktree Operations**: Create, rename, archive, and delete worktrees
- **Workspaces**: Track a plain folder of repositories and run agents in it —
  at its root or inside any repository it holds — with every session started
  anywhere inside listed in one place
- **TUI Editor Integration**: Opens TUI editors (vim, nvim, helix, etc.) in tmux windows
- **Claude Code Integration**: Track and resume Claude Code sessions per worktree
- **Agent Status**: Every Claude tab shows what its agent is doing — a
  spinner while it or any of its subagents works, `!`/`?` when it needs you, `✓`/`✗` when it finished
  while you were elsewhere — in the tmux tab, the sidebar, the session card,
  and your terminal's own tab title
- **Session Management**: See which sessions are live in a tmux window,
  rename, pin, and delete sessions, and read each conversation's branch,
  token totals, and estimated cost off its card
- **GitHub Issues**: Create a worktree straight from an issue assigned to you
- **Multi-Forest Support**: Manage multiple forest directories via CLI argument
- **tmux Native**: Runs inside tmux for a cohesive terminal experience
- **Single Binary**: One static executable, nothing else to install

## Requirements

- tmux
- [gh](https://cli.github.com/) (optional, for GitHub integration)
- Rust 1.88+ (only if you build from source)

## Installing

### Quick Install (recommended)

Downloads the prebuilt binary for your platform and verifies its published
checksum before installing.

```bash
curl -fsSL https://raw.githubusercontent.com/flipbit03/forestui/main/install.sh | sh
```

### Install with cargo

```bash
cargo install forestui --locked
```

Prebuilt binaries are published for:

| Platform | Target |
|---|---|
| Linux x86_64 | `x86_64-unknown-linux-musl` |
| Linux aarch64 | `aarch64-unknown-linux-musl` |
| macOS Apple silicon | `aarch64-apple-darwin` |

The Linux binaries are statically linked, so they carry no glibc floor and run
anywhere. Intel Macs and every other platform build from source with
`cargo install forestui`.

### Updating

forestui keeps itself up to date. It checks for a new release in the background
after the UI is up — never blocking startup — and once a newer version is in
place, the title bar says so until you restart:

```
forestui v2.0.0 (v2.0.1 ready — restart to update)
```

Quit and reopen forestui to pick it up; your tmux windows are untouched.

A binary installed from a release replaces itself. One installed with
`cargo install` reports the new version in the title instead of recompiling
underneath you, so you can update when it suits:

```bash
cargo install forestui --locked
```

Pass `--no-self-update` to skip the check entirely. A build from source
(version `0.0.0`) never updates itself at all.

## The Claude integration

One installable plugin gives forestui three abilities: shared names,
liveness, and agent status. Each tmux tab and the Claude session inside it stay under one name —
a session opened from forestui is named after its tab from the moment it
opens, renaming the tab renames the session, and `/rename` inside Claude
renames the tab; the name is used verbatim, no prefix added or stripped, and
resuming keeps it. And every session on the machine reports where it is
running, so forestui sees sessions it did not start — a `claude -r` typed
into a hand-made window, or a terminal with no tmux at all.

Every session card shows what forestui knows about the conversation: the
branch it last saw, and its token totals with an estimated cost. Whether a
session is running is decided by its **process**, not by any file or tab name:
forestui finds every claude process on the machine and walks up its process
tree to see where it runs, so exiting Claude with Ctrl-C, restarting it with
the up arrow, a crash or a `kill -9` all show on the card at once. A running
session's card offers **Go to tab** instead of launching Claude again; one
stopped with Ctrl-Z says **Suspended (Ctrl-Z)**; one running somewhere
forestui will not take you — another tmux session, a terminal with no tmux
— says **Live elsewhere** and offers nothing to start, because two Claudes
on one conversation would fork it. A session running twice is flagged as a
duplicate, with a Go to tab for each copy in forestui's tabs. Cards also carry `Rename` (a live session renames through its tmux
window, a stopped one through its transcript), `Pin` (pinned sessions stay at
the top of the list however old they get; reorder them with `K`/`J` while the
cursor is on a pinned card), and `Del` (permanent, confirmed, and refused
while the session is running anywhere).

forestui **installs the plugin by itself** when it finds Claude on the
machine, and keeps it updated from then on. If you uninstall it — from
Settings › Claude, or the command line — forestui remembers, and never
installs it again by itself; installing it by hand undoes that.

```bash
forestui --claude-plugin status      # what an install would write
forestui --claude-plugin install
forestui --claude-plugin uninstall   # and stop forestui reinstalling it
```

This installs a Claude Code plugin as its own directory. Your
`~/.claude/settings.json` is not modified and your existing hooks are
untouched. Only windows forestui opened are affected — a `claude` you start
yourself, in or out of tmux, is left alone.

### Agent status

With the plugin installed, every Claude session reports what it is doing, and
forestui shows it everywhere at once:

```
 0:forestui  1:yolo◐forestui  2:yolo!forestui:2  3:claude?spike  4:claude✓fix-bug  5:claude✗broken  6:edit|forestui
```

| Icon | Meaning |
|---|---|
| spinner (`◐ ◓ ◑ ◒` by default) | working — thinking, writing, running a tool — itself or through its subagents |
| `!` | waiting for you to approve a tool, also one a subagent wants to run |
| `?` | waiting for you to answer a question |
| `✓` | finished while you were not looking; clears when you look |
| `✗` | ended on an API error while you were not looking; clears when you look |

The spinner goes on until the session is really free. A turn that ends while
its subagents still run, or a `/goal` that sends Claude back to work, is not
the end, and shows no `✓`. A command left running in the background does not
count as work: a dev server would spin all day.

The session card says more. Its first line adds how many agents are running
(`◐ working · 2 agents running`), background commands (`1 command running`) and
why a turn failed (`✗ usage limit`). While Claude waits for you, the card shows
what it asks in place of the last message:

```
api:limits · ● live · ! needs permission · 1 agent running

user: Add per-client rate limits with a sliding window
wants to run: cargo bench --bench window
```

Every tab forestui opens reads `<tag>|<name>`: the **tag** says what opened
the window — `claude`, `yolo`, a custom button's tag, `edit`, `term`, `files`
— and is drawn dimmed, never part of the name. The name is the worktree's
(`myrepo:feature`), the same string as the Claude session and its Remote
Control name. The icon takes the separator's place, so a tab never changes
width as its agent starts and stops; it is coloured on inactive tabs and in
the tab's own colour on the active one. The icon also sits in front of the
worktree in the sidebar and on the session card.

Settings → Appearance shapes the tabs, with a live preview: dim the tag or
not, put the icon at the start, in the middle (the separator's slot) or at the
end, and pick the separator (`|` by default, or `│ ┃ - · • › » /`, a blank,
or any single one-column character) and its colour. Save applies it to every
tab at once. Tabs keep their tags when forestui exits, and forestui picks
them up again on its next start.

Where one icon stands for several sessions — your terminal's window title, a
sidebar row with more than one session, a collapsed repository — it does not
pick one: it **rotates** through every different state there is, about a
second each, in the order `!` `?` `✗` `✓` spinner, all of them in step. A
finished session never hides one that is still working; the spinner keeps
spinning during its turn.

The window title reads `◐forestui-forest (my-host)`: the icon, the forest,
and the machine's short hostname — untick Settings → Terminal → *Show
hostname in title* to leave the hostname out.

Windows Terminal and Ghostty also draw an **activity ring** on the tab icon
(OSC 9;4): it follows the title's rotation through what is *in progress* —
spinning while something works, the paused/warning look while something
waits on you, error on an error. A `✓` never reaches the ring: alongside a
working agent the ring keeps spinning, and on its own it means nothing is in
progress, so there is no ring. The ring is *Auto* by default — on only when
forestui can tell it is in one of those terminals, because others may show it
as a notification. Over SSH it usually cannot tell; set Settings → Terminal →
*Activity ring* to *On*.

"Looking" means the window is the active one in a terminal that has focus —
a turn that finishes on the window in front of you leaves no `✓`, but one that
finishes while you are in another app does.

Settings → Appearance picks the spinner (half circle, quarter circle,
braille, dots, line, pulse, arrows or a static dot) and its speed (100, 200,
300, 500, 1000 or 1500 ms; 500 by default). Every glyph is plain single-width Unicode; no Nerd Font is
needed.

forestui only changes tmux options on the windows it opened and on its own
session (`window-status-format` copies of yours with the tag and icon added,
`set-titles`). When it exits it hands them back, except that the tabs it opened
keep their tags. On the server as a whole it turns on `focus-events`
(explained below) and, unless your tmux already says so, tells tmux that your
terminal has true color. That one stays: the tabs outlive forestui and need it. If you reload `.tmux.conf`, the copies follow within a second.

### Remote Control

Every session forestui opens — `Claude`, `YOLO`, custom buttons, and resumes
from a session card — starts with `--remote-control`, so it can be picked up
from claude.ai or the Claude app without remembering to `/rc` first. The
remote session carries the same name as the session and its tmux tab, and
follows `/rename`. It is on by default, including for an existing install
after an update; untick Settings → Claude → *Start sessions with Remote Control*
to turn it off. Windows already open keep whatever they started with.

Claude Code has its own *Enable Remote Control for all sessions* in
`/config`; that one reaches every `claude` on the machine, this one only the
sessions forestui starts.

## Usage

```bash
# Start with the default forest directory (~/forest)
forestui

# Start with a custom forest directory
forestui ~/my-projects

# Show help
forestui --help

# Stop asking the terminal to report pointer movement, or focus changes
# (see "If tmux's prefix key stops working")
forestui --no-hover
forestui --no-focus-events
```

### Keyboard Shortcuts

Focus moves between the sidebar and the detail pane with `Tab`. Inside either
pane, `↑`/`↓` move and `Enter` activates.

| Key | Action |
|-----|--------|
| `Tab` | Switch focus between sidebar and detail pane |
| `↑` / `↓` | Move within the focused pane |
| `Enter` | Select a row / activate the focused control |
| `a` | Add a repository or workspace |
| `w` | Add worktree |
| `e` | Open in editor |
| `t` | Open in terminal |
| `o` | Open in file manager |
| `n` | Start Claude session |
| `y` | Start Claude session (YOLO mode) |
| `h` | Toggle archive on the selected worktree |
| `A` | Show or hide the archived section |
| `d` | Delete a worktree; remove a repository or workspace from forestui |
| `s` | Settings |
| `r` | Refresh |
| `q` | Quit |

The footer lists only the keys that do something for what is selected: a
repository has no `h`, a workspace has no `w` or `h`.

In modals: `Tab` / `Shift+Tab` move between fields, `Enter` activates, `Esc`
cancels. Confirmation dialogs also accept `y` and `n`. The custom-buttons
manager uses `a` add, `e` edit, `d` delete, `K` / `J` reorder, `s` save.

### Mouse

The mouse works everywhere the keyboard does. Controls light up as the pointer
crosses them, so what is clickable is visible rather than guessed at:

- **Click** a repository or worktree in the sidebar, a control in the detail
  pane, a field to focus it, any modal button, or a key in the footer bar —
  clicking `s Settings` there is the same as pressing `s`.
- **The `▼` / `▶` twisty** beside a repository folds its worktrees away without
  changing what is selected.
- **The scroll wheel** scrolls whichever pane the pointer is over, whether or
  not it holds the keyboard focus.
- **The scrollbar** can be dragged, and clicking its track pages to that point.

### If tmux's prefix key stops working

tmux drops a pending prefix when the next thing it receives is a key it cannot
find in its `prefix` key table, and a mouse or focus report is such a key. So
`C-a` followed by one of those silently does nothing, and the key you typed
after it is lost.

forestui asks the terminal for two reports that can land in that gap. Either
can be turned off:

| Flag | You lose | The prefix stops being eaten by |
|------|----------|---------------------------------|
| `--no-hover` | controls no longer light up under the pointer; clicks, wheel and drag still work | pointer movement (`?1003h`), while forestui's pane is active |
| `--no-focus-events` | no refresh the moment you return to the window — folder changes, switching back to its tmux window and `r` still do it | focus changes, in every window on that tmux server |

`focus-events` is a tmux *server* option, and forestui turns it on. It hands it
back on exit, including after a run that was killed before it could — but if
your own tmux config turns it on, it stays on and the flag cannot help with
that half.

### TUI Editor Integration

When your default editor is a TUI editor (vim, nvim, helix, nano, etc.),
forestui opens it in a new tmux window tagged `edit` and named after the
worktree, or switches to the one already open there — even after you rename
its tab. This keeps your editing session organized alongside forestui and any
Claude sessions.

Supported TUI editors: `vim`, `nvim`, `vi`, `emacs`, `nano`, `helix`, `hx`,
`micro`, `kakoune`, `kak`

### Workspaces

Not everyone works one repository at a time. A **workspace** is a plain folder
— typically one holding several repositories — that you run Claude in for work
spanning them, and sometimes inside one of those repositories for a smaller
task. forestui shows it as a tree: the workspace, the git repositories
directly inside it, and their worktrees.

```
▼ 📁 acme          ← sessions here start in ~/work/acme; its list is the whole tree
  ▼ api            ← a full repository: worktrees, Git Pull, issues, its own sessions
    └─ feat        ← a worktree, created in <forest>/acme/api/feat
    web
```

- **Adding one:** press `a` and give the folder's path. A folder containing
  `.git` becomes a repository; any other folder becomes a workspace, with a
  name you can edit (it starts as the folder's name). Its repositories show up
  by themselves — any repository you had already added from inside it moves
  under it — and new ones appear as you create them.
- **Each node starts things in its own folder.** Select the workspace to open
  Claude, the editor or a terminal at its root (window `acme`); select a
  repository to start inside it (`acme:api`); select a worktree for that
  (`acme:api:feat`).
- **The workspace's recent sessions are its whole tree** — the root, any
  folder inside, its repositories and their worktrees — each card saying where
  it ran (`in api/`, `in api:feat`); resuming one runs it there. Its sidebar
  row shows the agent status of everything in the tree. A repository's own
  page lists only its own sessions.
- **Folders that disappear** — deleted, renamed, an unmounted drive — drop out
  of the sidebar and come back by themselves, as they were, when the folder
  does. Removing a workspace (`d`) stops tracking it and the repositories
  inside it; no folder is ever touched. A repository inside a workspace has
  no remove of its own.

forestui notices folder changes — workspaces, worktrees made outside it,
Claude's transcripts and heartbeats — through filesystem events rather than
by re-checking on a timer, and re-checks everything when you switch back to
it or press `r`. Folders on network mounts or WSL's `/mnt/*` may not report
changes live; the re-check covers them.

Workspaces are saved per forest.

**Resizing the sidebar:** drag the line between the sidebar and the page with
the mouse. The width is remembered (in `~/.config/forestui/settings.json`);
double-click the line to put it back.

### Multi-Forest Support

forestui stores its state (`.forestui-config.json`) in the forest directory
itself, so you can manage multiple independent forests:

```bash
forestui ~/work      # Uses ~/work/.forestui-config.json
forestui ~/personal  # Uses ~/personal/.forestui-config.json
```

User preferences (editor, theme, branch prefix, custom Claude buttons) are
stored globally in `~/.config/forestui/settings.json`, and every running
forestui follows them: a change saved in one shows in the others at once,
whatever forest they are on. So does an edit made to the file by hand.

### Themes

Settings → Appearance → Theme opens a picker over 32 named palettes — Dracula, Nord,
Gruvbox, Solarized, the Catppuccin and Rosé Pine and Tokyo Night families,
GitHub, SynthWave '84, and more — with the app behind the dialog live-previewing the
highlighted theme. Enter applies, Esc reverts, Save persists. The default,
Forest Dark, is the palette forestui has always had. The chosen theme is
stored in `theme_name`.

## Configuration

Settings are stored in `~/.config/forestui/settings.json`:

```json
{
  "config_version": 1,
  "default_editor": "nvim",
  "branch_prefix": "feat/",
  "theme_name": "forest-dark",
  "custom_buttons": [
    {
      "label": "Opus",
      "prefix": "opus",
      "command": "claude --model opus"
    }
  ],
  "remote_control": true,
  "title_hostname": true,
  "tab_tag_dim": true,
  "tab_icon_position": "middle",
  "tab_separator": "|",
  "tab_separator_colour": "colour75"
}
```

This file and each forest's `.forestui-config.json` carry a `config_version`,
and a newer forestui updates them by itself on start. The original is never
lost: it is kept beside the file first, as `settings.json.v0.bak` (the number is
the old version). A file that cannot be read does not stop forestui either. It
starts with what it could read, keeps the original as `settings.json.corrupt`,
and says so. A backup is never overwritten, and there is one for each old
version: the first.

`settings.json` can be a link into your dotfiles. It stays one, and the file is
created there if it is missing. If its folder is missing, forestui says so and
saves nothing.

Press `s` in the app to open Settings. It has four tabs — **General**
(editor, branch prefix; an editor from the file that is not in the list shows
as `zed --wait (custom)`), **Appearance** (theme, spinner style and speed, the
tmux tab look),
**Claude** (the Claude Code integration, Remote Control, custom buttons) and
**Terminal** (hostname in the title, the activity ring). Click a tab, or
press ←/→ on the tab bar, or Ctrl+←/→ from anywhere in the dialog; one Save
keeps the changes on every tab.

Custom Claude buttons add extra entries to the CLAUDE section of the detail
pane. Each one opens a tmux window named after the worktree and tagged with
the button's tag (`prefix` in the JSON), running its command verbatim. A command containing `--dangerously-skip-permissions` is
styled red.

## Development

```bash
# Clone and enter the repo
git clone https://github.com/flipbit03/forestui.git
cd forestui

# Install the toolchain components
make dev

# Run checks (format, clippy, typecheck, tests)
make check

# Format code
make format

# Run the app
make run

# Try this checkout hands-on, sandboxed: run from a terminal tab outside tmux.
# Private tmux server, HOME and Claude config (your login is copied in), a
# throwaway forest; your real tmux and forestui are never touched, and closing
# the tab deletes it all. --repo <path> clones a real repository in instead of
# the demo one; --workspace <path> stages a real workspace (its repositories
# cloned) instead of the demo `acme`. It prints a command for a second
# terminal tab that starts another forestui on another forest.
scripts/sandbox.sh
```

See [CLAUDE.md](CLAUDE.md) for AI-assisted development guidelines, and
[doc/acceptance/PLAYBOOK.md](doc/acceptance/PLAYBOOK.md) for the `tu`-driven
acceptance playbook.

## Compatibility with forest (macOS)

forestui is designed to coexist with [forest](https://github.com/ricwo/forest)
for macOS:

- Both apps can share the same `~/forest` directory for worktrees
- Each app maintains its own state file:
  - forest: `.forest-config.json` (stored in `~/.config/forest/`)
  - forestui: `.forestui-config.json` (stored in the forest folder itself)
- Worktrees created by either app work seamlessly with both

**Key difference:** forestui stores its state inside the forest folder
(`~/forest/.forestui-config.json`) rather than in a global config directory.
This design enables multi-forest support — you can run `forestui ~/work` and
`forestui ~/personal` with completely independent state for each.

## License

MIT
