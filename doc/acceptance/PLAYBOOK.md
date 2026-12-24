# forestui acceptance playbook

What forestui must do, as numbered cases driven in a real terminal with `tu`.
Case numbers are stable: the sweep and the committed frames refer to them. Retired numbers are never reused.

- **P0**: must pass before a change that touches the area is merged.
- **P1**: should pass; an exception is written down in the PR.
- **P2**: rarely-hit paths.
- **sweep**: automated by `scripts/tu-sweep.sh`. Everything else is by hand.

## Ground rules

The `test-forestui` skill has the full recipe. In short:

1. Never call `tmux` from a shell of your own. All tmux goes through `tu`, with
   `--env TMUX_TMPDIR=<throwaway>` and `env -u TMUX` in front of the command.
2. Isolate `HOME` too. forestui writes `~/.config/forestui/` and reads
   `~/.claude/`.
3. Never point a run at the real `~/forest`.
4. Drive a **built binary** by absolute path, not `cargo run`: outside tmux
   forestui re-executes itself inside it.
5. Take PNGs (`tu screenshot --png`) whenever color, focus or the active tab
   matters. Text frames cannot show them.
6. Wait on what the screen says (`tu wait --text`), not on fixed sleeps.
7. One tu-driving script at a time, and clean up only what this run created.

## The sweep

```bash
scripts/tu-sweep.sh main ./target/release/forestui   # refreshes the committed baseline
scripts/tu-sweep.sh mine /path/to/another/forestui   # any other label is a local capture
scripts/tu-compare.sh mine              # text frames and tab lists, against `main`
scripts/tu-composite.sh mine other      # PNG pairs, side by side
```

| Artifact | Path | Committed |
|---|---|---|
| Text frame | `doc/acceptance/baseline/<label>/UC-NN-<slug>.txt` | only `main` |
| On-disk and tmux facts | `doc/acceptance/baseline/<label>/ASSERTIONS.txt` | only `main` |
| Screenshot | `doc/acceptance/screenshots/<label>/UC-NN-<slug>.png` | no |
| Pairs | `doc/acceptance/screenshots/composite/` | no |

Frames are normalized: temp paths, SHAs, relative times, the tmux clock, the
machine name and the dev window's timestamp are masked, so two runs of one build
match and a difference means a change. An unexpected difference is a regression;
an expected one refreshes the baseline in the same commit.

The sweep builds its own forest, `HOME` and tmux server, and stubs `vim`, `mc`,
`claude` and `gh`. Its fixture:

- repositories `alpha` (worktree `wt-a` on `feat/wt-a`) and `beta`, neither with
  a remote; untracked `gamma`, which owns a worktree outside the forest
- three sessions in `alpha`, two GitHub issues, one custom button `Opus`
- the plain folder `work/acme` holding repositories `api` and `web` and a plain
  folder `notes`; its sibling `acme-other`; `work/second` holding `svc`; the
  untracked repository `src/delta`

A section the fixture leaves empty is a section nobody compares: UC-95 and UC-96
guard that.

## By-hand fixture

Two repositories with no remote, `alpha` with branches `main`, `develop` and
`feature/login`, and `beta` with an untracked file; an empty forest folder; an
isolated `HOME`. Real Claude behavior (hook timing, dialogs, transcripts) needs
`scripts/sandbox.sh`, driven under `tu` as the skill describes.

---

## A. Startup and tmux entry

### UC-01: Cold start creates its own tmux session (P0)
Launch outside tmux. The header reads `forestui v<version>`; the window list
shows `0:forestui-dev-<HHMM>*` for a source build; the footer lists the keys; the
sidebar box says what `gh` answered (`unauth'd` in an isolated `HOME`).
**Fails if** there is no status bar, or the session is not
`forestui-<slug of the forest folder>`. The bar cuts the session's name to ten
columns by default, so read it from the outer title or `tmux ls` under `tu`.

### UC-02: A release build's window is plain `forestui` (P1)
Any version but `0.0.0`: the window is `0:forestui`, with no `-dev-` suffix.

### UC-03: `--dev` forces the dev window name (P2)
**Fails if** the flag is lost in the relaunch inside tmux.

### UC-04: A second terminal joins as a grouped session (P0)
Launch again on the same tmux server. It attaches to the running forestui: one
process, one forestui window, the same tabs, and the status bar shows the base
session's name rather than the grouped one with its pid.

### UC-05: Session alive, forestui closed: a new window (P1)
Open a terminal tab, `q`, launch again from a shell. The same session is reused
and gets a new forestui window; no second session appears.

### UC-06: A missing forest folder is created (P0)
The folder exists after start and is empty: no config is written until something
changes.

### UC-07: An empty forest shows the welcome (P1)
The page shows `forestui`, `Git Worktree Manager` and
`Select a repository or worktree`.

## B. Sidebar

### UC-08: The first repository added is selected (P0)
`a`, path, `Enter`: the row appears and the page reads `Repository: alpha`.

### UC-09: `Up`/`Down` walk the tree and the page follows (P0)
No `Enter` needed, and the ends do not wrap.

### UC-10: Repositories keep insertion order (P1)
Never sorted.

### UC-11: A branch is shown only when it adds something (P1)
`hot [release-2]`, but no brackets when the branch is just the prefix and the
worktree's name. A row cut by the sidebar's width reveals itself on hover.

## C. Repository page

### UC-12: Full layout (P0)
Top to bottom: MAIN REPOSITORY (`Repository:`, `Branch:`, `Commit:`), `Git Pull`
and `Add Worktree`, LOCATION, OPEN IN, CLAUDE: NEW SESSION, CLAUDE: RECENT
SESSIONS, the GitHub issues with `↻`, MANAGE with `Remove Repository`.

### UC-13: `Git Pull` without a remote is disabled (P0)
It reads `↓ Git Pull (No remote)`, is dimmed, keeps its place in the focus order,
and neither `Enter` nor a click runs it.

### UC-14: A dirty tree is not reported (P2)
The page looks the same as for a clean one.

### UC-15: Issues load without blocking (P2)
The refresh control spins while `gh` runs, then returns to `↻`; the app stays
usable meanwhile.

## D. Worktree page

### UC-16: Full layout (P0)
WORKTREE (`Repository:`, `Worktree:`, `Branch:`, `Based on:   <branch> (<sha>)`,
`Commit:`), `Git Pull`, LOCATION, OPEN IN, the two CLAUDE sections, RENAME with
both fields filled in, MANAGE with `Archive` and `Delete`.

### UC-17: An archived worktree offers `Unarchive` (P1)
It stays selected after `h`, though its row moves.

### UC-18: Rename the worktree from its field (P1)
See UC-78 for the outcome.

### UC-19: Rename the branch from its field (P2)
See UC-79. A git failure is a notification, not silence.

## E. Keys

Global keys work whichever pane has the focus. The footer is the only list of
them, and it is complete.

### UC-20: `t` opens a shell in the folder (P0)
A tab `term|alpha:wt-two`, active, in the worktree.

### UC-21: `n` and `y` open Claude (P0)
`claude|alpha:wt-two` and `yolo|alpha:wt-two:2`; only the second runs with
`--dangerously-skip-permissions`. Claude is a job of an interactive shell, so the
tab survives it.

### UC-22: `e` opens the editor (P0)
A terminal editor gets a tab `edit|alpha:wt-two` in the worktree. Any other editor
is started detached, with a notification and no tab.

### UC-23: `o` opens the file manager (P1)
`files|alpha:wt-two`, running `mc`.

### UC-24: Names are unique within a kind (P0)
More terminals are `:2`, `:3`; an editor of the same name causes no suffix.

### UC-25: `e` again returns to the same editor (P1)
No second tab, even after the first was renamed (UC-100).

### UC-26: retired (`?` help)

### UC-27: `q` quits forestui and nothing else (P0)
The other tabs, their processes and the tmux session stay.

### UC-28: Nothing selected, nothing happens (P1)
In an empty forest `t`, `e`, `o`, `n`, `y` and `w` do nothing.

## F. Dialogs

### UC-29: Add: the path is checked as it is typed (P0)
Empty: no line. `Path does not exist`; `Path is not a directory`; a folder with
`.git` reads `Adds a Repository: <name>`; any other folder reads
`Adds a Workspace` and shows a name field (UC-103). The footer hides under a
dialog.

### UC-30: Add: `Enter` in the path field submits (P1)

### UC-31: Add Worktree: name, preview, branch (P0)
Characters outside `[A-Za-z0-9-_]` never enter the name. The preview shows the
folder it will create, and the branch follows as `<prefix><name>` until edited.

### UC-32: Add Worktree refuses what cannot work (P1)
A missing name or branch, an unknown existing branch, and an existing folder each
say so in the dialog, which stays open.

### UC-33: Existing branches: search (P0)
The unfiltered count reads `<n> branches`; typing `log` leaves `feature/login`
with the match highlighted and `1 match`. Best match first: exact, prefix, word
start, anywhere, then fuzzy.

### UC-34: Settings: four tabs, one Save (P0)
General (editor, branch prefix), Appearance (theme, spinner, tabs), Claude (the
integration, Remote Control, custom buttons), Terminal (title, activity ring).
Tabs switch with a click, `←`/`→` on the tab bar, or `Ctrl+←`/`→` anywhere, and
keep unsaved edits. Save writes `~/.config/forestui/settings.json`, says
`Settings saved`, and applies at once. An editor in the file that is not in the
list shows as `zed --wait (custom)`: it can be cycled away from and back to, and
any save keeps it.

### UC-35: `Esc` cancels every dialog (P1)
The settings file is unchanged, and a previewed theme is put back.

### UC-36: Delete asks first (P0)
A worktree: `Delete Worktree`, `Permanently delete '<name>'?`. A repository:
`Remove Repository`, and no file is touched.

### UC-37: A custom button reaches the page (P1)
Its tag follows its label until edited. The new button opens a tab with that tag
and runs the command as written. Duplicate labels and tags are refused.

### UC-38: Create a worktree from an issue (P2)
Needs a real, authenticated `gh`. The name is `<number>-<slug>`, the base branch
prefers the remote's, and `Fetch` spins while it runs.

## G. tmux tabs and terminals

### UC-39: Two terminals navigate independently (P0)
Switching tabs in one leaves the other where it was.

### UC-40: A new tab opens only where it was asked for (P0)
The other terminal lists it but does not move to it.

### UC-41: A repository's tabs have its bare name (P1)
`term|alpha`, with no worktree half.

## H. Errors and edge cases

### UC-42: A worktree folder deleted by hand (P0)
Its entry is dropped when git no longer lists it; until then its page shows
`MISSING` and Git Pull is disabled. Opening anything else there answers
`Directory no longer exists: <path>`. Nothing crashes.

### UC-43: Opening a tab for a missing folder (P1)
`Directory no longer exists: <path>`, and no tab: tmux would open one in the
home folder without a word.

### UC-44: Deleting a worktree (P0)
Gone from the disk, from `git worktree list`, from the config and from the
sidebar; the repository is selected.

### UC-45: No `gh` at all (P1)
The sidebar says `missing` and everything else works.

### UC-46: A corrupt config (P0)
forestui starts, empty, and says so. See UC-117.

### UC-47: Slow commands never block the keys (P1)
With a `gh` that sleeps for 30 seconds, every key still answers at once.

## I. Saved state

### UC-48: A repository's entry (P0)
`id`, `name`, `source_path` as typed, `worktrees`.

### UC-49: A worktree's entry (P0)
`path` is resolved; `base_branch` and `created_from_ref` are recorded once, when
it is created; `is_archived` follows `h`.

### UC-50: Archived worktrees stay reachable (P1)
They sit in an `Archived` section, which `A` shows and hides. Hiding it with one
of them selected moves the highlight and the page to its repository, or to the
workspace that one is folded away in. Any other selection stays.

### UC-51: A restart restores everything but the selection (P0)
The first repository is selected.

### UC-52: Two forests share nothing but the settings (P1)
Separate configs, separate tmux sessions. The settings are live: see UC-119.

## J. Single keys (sweep)

| Case | P | Key or state | Must show |
|---|---|---|---|
| UC-53 | 0 | boot | `Repository: alpha`, its branch and commit, `Git Pull (No remote)` |
| UC-54 | 0 | the worktree selected | `Worktree:   wt-a`, `Based on:   main (<sha>)` |
| UC-55 | 0 | `a` | the path field, its placeholder visible though focused |
| UC-56 | 0 | `w` | `to alpha`, the name and branch fields, `New Branch` / `Existing` |
| UC-57 | 0 | `s` | General; two tabs right, `1 custom button configured` |
| UC-58 | 0 | `d` | `Permanently delete 'wt-a'?` and nothing deleted |
| UC-59 | | retired | |
| UC-60 | 0 | `e` | `edit\|alpha:wt-a` |
| UC-61 | 0 | `t` | `term\|alpha:wt-a` |
| UC-62 | 1 | `o` | `files\|alpha:wt-a` |
| UC-63 | 0 | `n` | `claude\|alpha:wt-a`, running `claude -n alpha:wt-a` |
| UC-64 | 0 | `y` | `yolo\|alpha:wt-a:2`, with the YOLO flag |
| UC-65 | 0 | `e` again | no new tab |
| UC-66 | 0 | `t` again | `term\|alpha:wt-a:2` |
| UC-67 | 1 | `A` | the archived section toggles |
| UC-68 | 0 | `h` | the worktree moves to Archived; the page moves to its repository while that section is hidden |
| UC-69 | 0 | `h` again | it returns |
| UC-70 | 2 | `r` | nothing changes |

## K. By hand only

### UC-71: Create from an existing branch (P0)
`w`, a name, `Existing`, search, pick, create: the worktree checks out that branch
(not a detached HEAD). `Create Worktree` stays disabled until the text is a real
branch.

### UC-72: Delete: `n` keeps, `y` deletes (P0)

### UC-73: Custom buttons: add, reorder, delete, save (P1)
`a`, `K`/`J`, `d`, `s`; the settings file has the final order.

### UC-74: Editing keys in a field (P1)
`Home`, `End`, `Delete`, `Backspace`, `Ctrl+U`.

### UC-75: Typing in a rename field fires no key (P0)
`q` types a `q`. `Esc` restores the value **and** returns the focus to the
sidebar, or the global keys would stay unreachable.

### UC-76: The sidebar cursor stops at the ends (P1)

### UC-77: Create from a real GitHub issue (P1)
As UC-38, to the end.

## L. Flows and mouse

### UC-78: Rename a worktree (P0, sweep)
The folder moves, the config follows, and git still finds the worktree.

### UC-79: Rename a branch (P0, sweep)
Git and the config agree.

### UC-80: Adding a repository adopts its worktrees (P1, sweep)
Wherever they live, with nothing to tick.

### UC-81: A second terminal (P0, sweep)
The same number of tabs in both; switching in one leaves the other alone.

### UC-82: Detach and relaunch (P0, sweep)
It reattaches to the one forestui window.

### UC-83: Click a sidebar row (P0, sweep)

### UC-84: Click a control on the page (P0, sweep)
Every control, not only the first.

### UC-85: Clicking a rename field only focuses it (P1)

### UC-86: Click in a dialog (P0, sweep)
A click on the page behind it does nothing.

### UC-87: Click a branch in the list (P1)
It is picked, and `Create Worktree` enables.

### UC-88: The wheel moves the pane under the pointer (P2)
Not the one with the keyboard focus.

### UC-89: Controls look like buttons (P1)
Three-row boxes; the focused one stands out, destructive ones are red.

## M. Looks and harness

### UC-90: Any-motion mouse reporting is on (P0, sweep)
Hover needs it. Repaints happen only when the hovered thing changes.

### UC-91: A dialog stands out from the page (P1)
Nothing behind it competes with it. The theme picker is the exception: the page
behind it is its preview.

### UC-92: Wide dialogs keep a margin (P2)

### UC-93: retired (`?` help)

### UC-94: Rules between sections, cards around items (P1)

### UC-95: The fixture fills every section (P0, sweep)

### UC-96: One frame shows the whole page (P0, sweep)
At 140 rows, sessions and issues included.

### UC-97: A Claude tab carries its birth stamp (P0, sweep)
`@claude_birth_name` equals the tab's name. Without it the name sync silently
ignores the tab.

### UC-98: The shell outlives Claude (P0, sweep)
After `Ctrl+C` the tab answers at a prompt.

## N. Tab tags (sweep)

The tag is a tmux window option, so these read the options back as well.

### UC-99: Every tab is tagged and named after its worktree (P0)
`1:edit|alpha:wt-a` … `7:opus|alpha:wt-a:3`, each with its kind, tag and path.

### UC-100: A renamed editor is still the editor (P0)

### UC-101: Save restyles every tab; Cancel none (P0)

### UC-102: Tags outlive forestui and are adopted again (P0)

## O. Workspaces (sweep)

### UC-103: The path decides the kind (P0)
`src/delta` adds a repository. `work/acme` adds a workspace, its name filled in.

### UC-104: Duplicates are refused (P0)
The same folder in another spelling; a repository inside a workspace; a name in
use.

### UC-105: A workspace is a tree (P0)
`📁 acme` below the repositories, with `api` and `web` under it and no row for
`notes`. Removing it asks, untracks its repositories, and touches no folder.

### UC-106: The footer shows the keys that apply (P0)
A repository inside a workspace has no `d`.

### UC-107: Its repositories are full repositories (P0)
A worktree of `api` lands in `<forest>/acme/api/<name>`.

### UC-108: Each row opens things in its own folder (P0)
`acme`, `acme:api`, `acme:api:feat`.

### UC-109: The workspace lists every session in its tree (P0)
Each card says where it ran and resumes there. The sibling's are not listed.

### UC-110: A vanished folder hides its row, and it returns (P0)
With no key pressed, and with its worktree names.

### UC-111: Repositories inside come and go live (P0)

### UC-112: Worktrees made elsewhere show within 3 seconds (P0)

### UC-113: Reports drive the status on both rows (P0)
A turn that ended with an agent still running keeps spinning; the last agent's
end stops it. A question wins over the spinner.

### UC-114: Adding a workspace absorbs its repositories (P0)
One entry each, never two.

### UC-115: The divider can be dragged (P0)
Saved on release, held between 20 columns and half the width, reset by a
double-click.

### UC-116: A moved pin keeps the cursor on its control (P0)
Pin three sessions, one of them live. With the cursor on any control of a
pinned card, press `K` and `J`. The card moves one place, the cursor stays on
the same control of the same card, and the pane scrolls to keep it in view.
At either end of the pinned block the key does nothing.

### UC-117: Config files migrate, and originals are kept (P0)
Start once on each of these, for `settings.json` and for the forest's
`.forestui-config.json`:

- **No `config_version`:** nothing is said. The file now carries the current
  version with everything in it, and the original is beside it as `.v0.bak`.
- **A higher `config_version` than this build writes:** what it understands is
  there, one notification names the backup, and the next start says nothing.
- **Broken JSON:** forestui starts on defaults, one notification names the
  `.corrupt` copy, and the file itself stays as it was until something is saved.
- **A read-only folder:** forestui starts and says so once. The file is never
  replaced without a copy.

A backup that exists is never overwritten. There is one for each old version, the
first, and no `.bak.2`. Broken files are numbered: each holds other text.

Then with `settings.json` as a link: to a file, to a missing file (a save creates
it there), and into a missing folder (a save fails and names the folder). The link
is never replaced, and forestui starts every time.

### UC-118: A tmux that stops answering never freezes forestui (P0)
Put a `tmux` first on `PATH` that holds back the replies of `tmux -C`, and hold
them. Press `t`, then move around, open Settings and close it: every key answers
at once. After the wait one notification says the window was not opened, or may
still open if tmux had already been asked for it, and nothing is opened a second
time. `e` pressed twice opens one editor. `q` waits, and a second `q` quits.

### UC-119: Settings are shared live (P0, sweep)
Two forestuis on two forests. A theme, a tab look or a sidebar width saved in one
shows in the other well under a second later, both ways, and so does an edit made
to the file. Then, with Settings open in one and a branch prefix half typed:

- a change saved in the other appears in the dialog, and the typed text stays
- Save writes the prefix only; Cancel brings nothing old back

A half-written file changes nothing. Nothing rewrites the file while idle.

### UC-120: The spinner lasts until the session is free (P0)
In `scripts/sandbox.sh`, with a real Claude. Watch the tab, the outer title, the
sidebar row and the card, which must agree:

| Do | Must show |
|---|---|
| two background subagents of different lengths | one unbroken spinner, `2 agents running`, then `1 agent running`; `✓` only after the last |
| a `/goal` that needs several turns | one unbroken spinner, no `✓` in between |
| a subagent that needs an approval | `!`, and on the card `wants to run: <command>`; the spinner is back at once when approved |
| a background shell command | no spinner; `1 command running` |
| `Esc`, with and without a subagent running | with one: still spinning; without: stops in half a second |
| stop a subagent (`x` on it) | the spinner stops |
| `claude --model no-such-model`, one prompt, and leave the tab at once | `✗ model not available` |
| `/model` | nothing changes |

### UC-121: True color is added once (P1)
Start forestui on three forests on one tmux server. `tmux show -s` (under `tu`)
lists one `*:RGB` and one `*:Tc`, and none are added when `~/.tmux.conf` has them.
They are still there after `q`.
