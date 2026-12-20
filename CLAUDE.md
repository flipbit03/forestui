# CLAUDE.md - AI Development Guidelines

This file provides context for AI assistants (like Claude) working on forestui.

## Never touch the user's live tmux

**This rule applies to every task in this repo, not just testing.**

Whoever works on forestui is, almost by definition, *running* forestui. That
is what makes this different from an ordinary "be careful" note: a live tmux
server is up right now, holding their actual work — editors mid-edit,
terminals mid-command, Claude sessions mid-conversation, laid out the way they
left them. It is not a risk to weigh against convenience; it is the default
state of this repo's development environment, and a bare `tmux` command from a
shell attaches straight to it.

The session running this task is very likely one of those windows — forestui
opens Claude sessions in tmux windows, and this is a Claude session. A stray
`rename-window`, `kill-window` or `kill-server` can destroy the user's work,
up to and including the conversation that issued the command.

- **Never run a bare `tmux` command** — not to look, not to list, not "just
  once". `tmux list-sessions` is as dangerous as `tmux kill-server`, because
  it is the step that convinces you the next call is safe.
- **Drive tmux only through `tu`**, with `TMUX_TMPDIR` pointed at a throwaway
  directory. The `test-forestui` skill has the exact invocation.
- **Exploring tmux behaviour is not an exception.** Learning what a tmux
  command does, probing options or hooks, reproducing something from the
  docs — all of it goes on an isolated server under `tu`. A separate `-L`
  socket looks like it solves this, and it does not: it relies on never once
  forgetting the flag, against a default that reaches the user's live
  session.

The `test-forestui` skill carries the full harness recipe, and its description
asks to be loaded before *any* tmux command, not only before testing — because
tasks that do not look like testing are exactly where this gets broken: a
spike, doc research, "just checking how tmux options work". The rule is
repeated here because this file is always loaded and a skill is not.

## Project Overview

forestui is a terminal UI for managing Git worktrees, built with Rust and
ratatui. It runs inside tmux and gives developers one place to manage many
worktrees, their editors, their terminals, and their Claude Code sessions.

It was a Python/Textual application through v0.9.x. The rewrite is in
`doc/rust-rewrite/` — spec, architecture, migration plan, and the `tu`-driven
acceptance playbook.

## Tech Stack

- **Rust 1.88+**, edition 2024
- **ratatui 0.30** for the TUI, **crossterm 0.29** (re-exported as `ratatui::crossterm`)
- **tokio** for background work and subprocesses
- **serde / serde_json** for the two JSON config files
- **clap** (derive) for the CLI

Git is driven by shelling out to the real binary, not through bindings. tmux
is driven over one persistent **control-mode connection** (`tmux -C`, see
"tmux control mode" below) — the same commands, inspectable, without a process
per call. Only the bootstrap in `cli.rs` starts `tmux` itself.

## Project Structure

```
forestui/
├── Cargo.toml
├── src/
│   ├── main.rs               # Entry point, tokio runtime, crash reporting
│   ├── cli.rs                # clap args + the tmux bootstrap (ensure_tmux)
│   ├── agent_status.rs       # Agent states, indicators, spinners, screen reading
│   ├── app/
│   │   ├── mod.rs            # App state, startup, sidebar, event folding
│   │   ├── agents.rs         # The agent status engine (tmux + panes)
│   │   ├── detail.rs         # Detail-pane content walk (single source of truth)
│   │   ├── keys.rs           # Keyboard input and the rename fields
│   │   ├── mouse.rs          # Hit testing, hover, wheel routing, scrollbar
│   │   ├── actions.rs        # What activating a control does; spawned flows
│   │   ├── workspaces.rs     # Workspaces: add/remove, scans, the repository tree
│   │   └── watch.rs          # Filesystem events for every folder check
│   ├── event.rs              # AppEvent + the single event channel
│   ├── modal.rs              # Modal stack: state, focus model, key handling
│   ├── models.rs             # Serde models (config file schemas)
│   ├── state.rs              # Persisted repositories (.forestui-config.json)
│   ├── theme.rs              # Colour palette and shared styles
│   ├── util.rs               # Paths, slugs, relative times, fuzzy branch search
│   ├── version_check.rs      # Startup self-update (see below)
│   ├── ui/
│   │   ├── mod.rs            # draw(): layout, header, footer, notifications
│   │   ├── sidebar.rs        # Repository/worktree tree
│   │   ├── detail.rs         # Repository and worktree detail panes
│   │   ├── modals.rs         # Modal overlays
│   │   └── widgets.rs        # TextInput and small helpers
│   └── services/
│       ├── git.rs            # Async git operations
│       ├── tmux.rs           # tmux window management
│       ├── tmux_control.rs   # The control-mode connection every tmux call uses
│       ├── tmux_status.rs    # Tab tags and agent icons as tmux options (pure)
│       ├── live.rs           # Where each Claude session runs, and its state
│       ├── pid_watch.rs      # A process's exit as an event (pidfd / kqueue)
│       ├── github.rs         # gh CLI integration
│       ├── claude_plugin.rs  # Installing the Claude Code title-sync plugin
│       ├── claude_session.rs # Claude Code session tracking
│       └── settings.rs       # User preferences + runtime forest path
├── assets/
│   └── claude-plugin/        # The Claude Code plugin, embedded in the binary
├── Makefile                  # Development commands
├── install.sh                # Installation script
└── README.md
```

## Development Commands

```bash
make lint         # cargo clippy --all-targets -- -D warnings
make typecheck    # cargo check --all-targets
make format-check # cargo fmt --check
make test         # cargo test
make check        # all of the above
make check-shipped # lint + tests under --features binary-release
make format       # cargo fmt
make run          # cargo run
make clean        # cargo clean
```

Always run `make check` before committing changes.

`make check-shipped` runs the same lint and tests with `--features binary-release`,
which is the configuration the release workflow builds. The default build
compiles strictly less code — the in-place updater is `#[cfg]`-ed out — so the
two fail differently, and a mistake inside the feature-gated block is invisible
to `make check`. CI runs both.

## Code Conventions

### Rust
- Edition 2024. Prefer let-chains (`if let Some(x) = ... && cond`) over nesting.
- No `unwrap()` or `expect()` on anything that can fail at runtime. Config
  parsing, subprocess spawning, and filesystem access all degrade gracefully —
  a corrupt config file must never block startup.
- Errors that reach the user become a notification, not a panic.
- Colours come from `theme.rs`. Never hardcode a `Color::Rgb` in a UI module.
- Comments explain *why*, not *what*.

### Immediate-mode UI
ratatui redraws the whole frame every event; there are no persistent widget
objects and no CSS. Three consequences shape the code:

1. **Focus is an index, not a widget.** `app/detail.rs::content()` walks the
   current selection once and produces the pane's full node list — text, cards,
   and every focusable control in order. `App::detail_items()` collects the
   focusable items from that list and `ui/detail.rs` renders the same list, so
   item N on screen is item N in the key handler *by construction*. To add or
   move a control, change the content walk; both consumers follow automatically.

   Activation goes through one more indirection: each frame the renderer
   snapshots the drawn items onto `App::drawn_items` (with each control's
   enabled bit), and a click or `Enter` resolves against that snapshot — never
   against a freshly derived list, which a background event drained in the same
   batch may already have reshaped. The snapshot is what was on screen, which
   is what the user acted on; a control drawn as disabled must not fire.
2. **Layout is `Layout`/`Constraint`, not stylesheets.** Sizes are computed per
   frame; nothing is "auto height".
3. **Mouse support is manual.** There is no widget tree to hit-test against, so
   every frame the renderers record the rectangle of each clickable thing via
   `App::push_hit(rect, HitTarget::…)`, and `App::handle_mouse` resolves a click
   against that list (last recorded wins, so a modal takes clicks from the panes
   it covers). A control that is drawn but never recorded is dead to the mouse —
   that was a real regression: the first Rust build enabled no mouse capture at
   all and every click did nothing.

   `main.rs` writes the mouse modes by hand rather than using crossterm's
   `EnableMouseCapture`, and **must keep `?1003h` (any-motion) among them** —
   without it the terminal never reports a bare pointer move, so hover becomes
   impossible rather than merely unstyled. Motion is affordable because
   `App::handle_mouse` sets `App::redraw` only when the *hovered target changes*.
   That gate is what stops a moving mouse repainting the app continuously;
   removing it brings back the flicker that motion reporting was first disabled
   for.
   The hover is also re-resolved after every frame (`App::refresh_hover`,
   from the last pointer position): a keyboard action can move a different
   control under a pointer that has not moved — Tab scrolling a Settings page
   — and the highlight must follow the cell, not the control that used to be
   there.

Controls are drawn as three-row bordered boxes from one builder in
`ui/widgets.rs`: `button_box`/`button_box_width` for modal buttons (Textual's
`min-width: 10`) and the same code via `boxed_rows`/`boxed_width` with no
minimum for the detail pane, whose boxes hug their labels. Use the matching
width function for the rectangle you record, so the hit region matches what
was drawn.

### Async and the event loop
Everything funnels through one `mpsc::UnboundedReceiver<AppEvent>` in
`event.rs`. Terminal input arrives from a blocking reader thread; background
work arrives from `tokio::spawn`.

**Never block the event loop.** For any operation that may take time (git, gh,
scanning session files):
1. Render immediately with a loading state (`app.sessions` / `app.issues` are
   `Option`, where `None` means "still loading").
2. `tokio::spawn` the work with a cloned `EventTx`.
3. Send an `AppEvent` when it completes; `App::handle_event` folds it into state.

Late results must be discarded when the selection has moved on — compare the
event's `path` against the current one before applying it.

**The main loop is the single writer of `.forestui-config.json`.** Background
tasks never load or save state themselves — they send their results as data
(`WorktreeAdded`, `WorktreesScanned`, `WorktreeRenamed`) and `App::handle_event`
folds them in and persists. Two writers means last-write-wins, and a user
action mid-flight silently clobbers the task's save. Success toasts belong in
the fold, not the task: a result the fold drops must not be announced.

**The worktree list is reconciled against git, not owned by the config.**
`git worktree list` is scanned in the background (startup, repo add, selection
change, focus return, `r`, and whenever the watcher sees the repository's git
admin folder change — see "Folder changes are events, not timers") and the
fold adopts, prunes and
branch-corrects via `AppState::reconcile_worktrees` — the config only
annotates worktrees (name, archived flag, sort order). A scan result is a
*snapshot*, so it must never outrank a fresher mutation: results carry the
repository's mutation epoch and fold as stale when a create/remove/rename
folded in between, and entries in `removals_in_flight` / `renames_in_flight`
are excluded from reconciliation entirely. Any new worktree-mutating flow must
bump the epoch in its fold and, if it has a mid-flight window a listing could
misread, register itself in an in-flight set.

**Folder changes are events, not timers.** Nothing re-checks a folder on a
clock (issue #74). `app/watch.rs` runs one `notify` watcher (inotify on Linux,
FSEvents on macOS). Its callback only hands raw events to a batching thread,
which gathers a burst for 250ms and sends it as one `AppEvent::Fs` — or, for
an overflowed queue (a `Rescan` event, which carries no path) or a watcher
error, `AppEvent::FsLost`, which reconciles everything; that is why it does
not use a debouncer crate, which drops such events. The fold maps each path
to a refresh with the pure `watch::classify`, which works from paths alone —
FSEvents coalesces kinds into flags. Events that only say something was
*opened or read* are dropped in the callback (`is_access_only`): inotify
reports those too, and forestui's own scans read the folders they watch
(`git worktree list` opens `.git/HEAD`), so forwarding them made every scan
trigger the next — an idle loop no frame would ever show. Every watch is non-recursive: the
heartbeat directory and Claude's `sessions/` registry (live scan), Claude's projects directory and the selected
pane's session folders (session scan), each repository's git common dir, its
`worktrees/` and every `worktrees/<name>/` (worktree scan — only `HEAD`,
`gitdir`, `locked` and folders coming and going count; `index`, `logs/` and
`*.lock` are noise), and
each workspace's folder, its parent (the folder vanishing or returning) and
its direct subfolders (a child becoming a repository; a plain file written in
a workspace's root costs one `stat` and nothing more).

- **Planning is off the loop.** What to watch is listed and resolved on a
  blocking task (`watch::plan`, from the plain-data `WatchInputs`) and comes
  back as `AppEvent::WatchPlan`; the fold applies it as one `paths_mut` batch
  (each separate call restarts the FSEvents stream on macOS) and caches the
  targets that event batches are classified against. A plan asked for while
  one runs is queued, not dropped.
- **Scans queue, they do not drop.** Each scan keeps its in-flight guard, but
  a request that arrives mid-scan sets a rescan flag (`sessions_rescan`,
  `worktree_rescan`, `workspace_rescan`) — with no timer to catch up, the last
  change of a burst would otherwise be lost for good.
- **Transcripts are throttled.** A working agent appends to its transcript
  many times a second and each session rescan re-parses it, so
  transcript-driven rescans run at most every 3s, with a trailing one owed to
  the burst's end (run from the UI tick — a deferred action, not a check).
- **Folder events repaint only through what they change**, like the scans.
- **What a watch can miss** — a parent deleted under a workspace, a mount
  that changed — `App::reconcile_all` catches: at startup, on terminal focus
  return, when tmux reports forestui's own window becoming the viewed one (the
  only signal under `--no-focus-events`), and on `r`; it also drops and
  re-adds every watch. The two return triggers share one reconcile within
  2s (`reconcile_on_return`); `r` and lost events always reconcile. An event naming
  a watched folder that is gone or back as another inode (removed, renamed,
  recreated — not merely touched) drops that watch and every watch below it
  at once, so the rewatch adds them afresh — an inotify watch follows the
  inode. Under tmux older than 3.2, which pushes no window notices, the live
  map alone keeps a 10s re-check (`LEGACY_LIVE_SCAN`).
- **Failure** is said **once** per run; a folder that vanished between the
  plan and the watch is not a failure. Without a heartbeat watch (the watcher
  would not start, say at the inotify instance limit) the agent engine falls
  back to its old per-tick `stat` of that one folder: a frozen agent status is
  the costliest thing a missing watch could cause.
- **A Claude's exit is an event too, not a timer** (issue #76). A Claude
  that dies without its `SessionEnd` hook (a crash, `kill -9`) changes
  nothing on disk, so no folder watch can see it. Every live claude process
  is watched for its exit instead (`services/pid_watch.rs`: a `pidfd` on
  Linux, a kqueue `EVFILT_PROC`/`NOTE_EXIT` on macOS, awaited through
  tokio's reactor), and an exit is a live scan at once — the badge goes
  within a fraction of a second, wherever the Claude ran. Only where exits
  cannot be watched (another platform, an old kernel — said once) does the
  agent engine re-check liveness every 5s (`LIVENESS_CHECK`) while a
  displayed session is working or waiting. A *stop* is not an exit: Ctrl-Z,
  `fg`, an exit to the shell and an up-arrow restart are seen through a
  `refresh-client -B` subscription to every pane's foreground command
  (`fui-fg`), which tmux pushes when it changes — a scan only when a pane's
  command moves to or from Claude, never for a build in a terminal tab.
  Every resume asks the process table first-hand before starting anything
  (`live::session_place`, off the loop, folded in `fold_resume_checked`):
  running in a forestui window is offered as a switch, running elsewhere is
  refused, and a check that could not run starts nothing. Delete asks the
  same before removing a transcript, refusing when it cannot tell. A scan
  that could not be taken (`ps` or tmux not answering) keeps the map it has
  rather than read every session as stopped.

**The tick must earn its repaints.** Ticks arrive ten times a second; an idle
frame repaints once a second (matching the second granularity of the relative
times on screen) and at full rate only while a spinner is actually visible.
Anything animated that is added later has to mark the frame dirty from
`App::on_tick`, or it freezes; anything that is not visibly changing must not.

### Services
Services are free functions in modules, not singletons. Shared caches (the
GitHub issue cache, the auth status) live behind a `OnceLock<Mutex<...>>` inside
the module that owns them.

## Key Design Decisions

### tmux Requirement
forestui requires tmux and re-executes itself into a tmux session when started
outside one. This enables TUI editors in tmux windows, session persistence, and
fast switching between editor, app, and Claude windows.

The re-exec uses `std::env::current_exe()`, so a `cargo run` build re-launches
itself rather than whatever `forestui` happens to be on `PATH`.

### The Claude integration: names follow tabs, liveness follows sessions

A tmux window forestui opened and the Claude session running in it carry the
same name, in both directions: renaming the tab renames the session, and
`/rename` renames the tab. The two are **one string, verbatim** — nothing is
added, stripped or parsed. A fresh window is the bare `<repo>:<worktree>`,
whichever button opened it, and its session is called exactly that. What
opened it — Claude, YOLO, a custom button — is not in the name at all: it is
the tab's **tag** (see "Tab tags" below), because the name is shared with the
session and its Remote Control name, and a launcher describes one run, not the
conversation. A name an older release gave a prefix (`yolo:thing`) stays
exactly as it is: names are the user's text, and nothing parses them.

It is carried by a Claude Code **plugin** — a directory under the Claude config
dir, which Claude discovers on its own. Installing therefore writes nothing to
the user's `settings.json`, and hooks they configured themselves are never
parsed or rewritten; plugin hooks and settings hooks both run. Enabling and
disabling is Claude's own business (`claude plugin enable|disable`), which is
why nothing here edits `enabledPlugins`.

**It installs and updates itself** (issue #76). At startup, off the loop,
`claude_plugin::auto_install` follows one pure table (`auto_action`): with
Claude on the machine, a missing plugin is installed unless the user opted
out, an outdated one or one whose files differ from this build's is
overwritten, and a current one — or one a *newer* forestui installed, so two
builds side by side never take turns — is left alone. Uninstalling (Settings
or `forestui --claude-plugin uninstall`) writes the opt-out file
`~/.config/forestui/claude-plugin-opted-out`, so it is never put back
unasked; installing by hand removes it. It is a file of its own, not a
`settings.json` key, because a forestui already running holds its settings
in memory and saves them whole — a CLI uninstall in another terminal would be
written back over. A source build (`0.0.0`) never installs by itself unless
`FORESTUI_PLUGIN_AUTO_INSTALL=1` — a `cargo run` must not rewrite the
user's real install; `scripts/sandbox.sh` sets it against its private Claude
config. One notification says what was done. `--claude-plugin status`
prints every path an install would write without writing any of them.

Three pieces make it work, and each is load-bearing:

A new session is named at launch, by passing Claude's own `-n` flag with the
window's name. That is not interchangeable with setting the title from a hook:
Claude draws the name in the prompt box from the first frame with `-n`, whereas
a title a hook sets at `SessionStart` is stored and never drawn — the session is
correctly named and looks unnamed. A hook still names one on its first prompt if
`-n` never reached it.

**A resumed session is not given `-n`.** It already carries the name it was
given, and the window's name may have picked up a `:2` from uniquifying against
a window still open for the same conversation — passing it would overwrite the
real name with the suffixed one. The hook adopts the stored name onto the
window instead.

- **`@claude_session_id`**, a second window option stamped the same way (from
  inside the window, ahead of the command), records which Claude session the
  window holds — the pre-minted `--session-id` for a fresh session, the
  resumed id otherwise. It does **not** decide liveness (see "Liveness is a
  fact about processes" below); it is the last resort for *which* session a
  claude process found in a forestui window runs, when no record covers it.
  Corollary: the shell history line for a
  fresh session remembers the *resume* form (`claude -r '<id>'`), because
  `--session-id` refuses to run once the session exists and the up arrow
  exists precisely for the second run.
- **Heartbeats** carry the session id, the claude process id and its start
  time (`proc_start`: the start field of `/proc/<pid>/stat`, else `ps -o
  lstart=` in UTC and the C locale — the same spelling `live::start_keys`
  reads back), plus the agent state. The plugin's `heartbeat.sh` runs inside
  *every* Claude session on the machine and keeps one file per session under
  `~/.config/forestui/live/`. The hook also re-stamps `@claude_session_id`
  on its window, healing a stale stamp left by an earlier launch.
- **`@claude_birth_name`**, a tmux window option stamped when the window is
  created, answers one question: did forestui open this window? A window the
  user made by hand carries none and is left alone, as is a bare `claude` in a
  plain terminal. It is written from *inside* the window, ahead of the command
  that needs it — stamping it from forestui after `new-window` returns is a
  separate tmux call, and a fast-starting Claude could reach its first hook
  before it lands.
- **`@claude_synced_name`** records the last agreed name. Two-way sync cannot
  tell which side moved from one value: equal names are ambiguous between
  nobody changing and both changing alike, and unequal names do not say who is
  stale. When both moved, the tab wins.
- **Window names reach a shell**, so they are quoted literally with single
  quotes rather than by any escaping heuristic. A session title can be set by a
  `SessionStart` hook in a repository's own `.claude/settings.json`, so by the
  time a name gets here it is not necessarily the user's own text. The shell
  reading it is *interactive*, where double quotes would not even stop zsh
  history expansion.

There is deliberately no off switch, per window or global. Installed means the
two names agree; not wanting that is an uninstall.

**Remote Control rides on the same name, so it is passed bare.** The Settings
checkbox (`remote_control`, on by default — a settings file without the key
loads it *on*, so updates pick it up; only an explicit `false` is off) adds
`--remote-control` to every launch
`claude_command_line` builds — both built-in buttons, custom buttons, resumes,
and the history line — and never gives it a value. With no value, Claude names
the remote session after the session itself: the `-n` name on a fresh launch,
the stored title on a resume, and it follows `/rename`; all three were checked
against the phone app. A value could only disagree with that, and on a resume
it would be the window's name — the `:2`-suffixed one the missing `-n` exists
to keep away. The value is optional (`--remote-control [name]`), so the flag is
always followed by `-r` or `-n`, never a bare word it could take as its name;
a test holds that line for built-in and custom launches alike. A custom command
that already asks for it (`--remote-control` or Claude's `--rc` alias, bare or
`=name`) is left alone — Claude reads `--remote-control` first, so ours would
override the button's name. A Claude too old to know the flag would refuse
every launch, so `services/claude_cli.rs` asks `claude --help` once at startup
and drops the flag only on a definite no; a probe that could not run keeps it.

### Liveness is a fact about processes

A running process is the only proof a session is live (issue #76). Files say
which session a process runs, never whether it runs: a crash skips every
cleanup hook, and on one machine 33 of 34 files in Claude's own
`~/.claude/sessions/` named dead processes. `services/live.rs` therefore:

1. reads the **records** first — heartbeats, and Claude Code's own registry
   `<claude config>/sessions/<pid>.json` (`sessionId`, `procStart`,
   `startedAt`, `updatedAt`, a busy/idle `status`; Claude's undocumented
   format, read field by field and never written or swept);
2. takes the **process table** — pid, ppid, state, age, comm, args, start
   time — straight from `/proc` on Linux (no process spawned, no `procps`
   needed), from `ps -A` elsewhere; after the records, so a record read
   first names a process that existed when the table was taken. Zombies are
   no process. A table that could not be read makes the whole scan "could
   not tell", which keeps the current map;
3. believes a record only while its pid runs, is Claude, and **started when
   the record says**: an exact start-time match where the record carries one
   (Claude's `procStart` compares on Linux only), else the process must not
   be younger than the record's `startedAt` — a reused pid fails either way.
   Stale heartbeats are swept; Claude's files are left alone;
4. when two records name different sessions for one process (right after
   `/clear` or `/resume`), the one **written last** wins; the heartbeat still
   gives the detailed state when it agrees (Claude's alone maps busy →
   working, anything else → idle);
5. places each process by **walking its ancestry** up to a pane of
   forestui's own tmux session (one `list-panes -s`): there it is a window
   (and the pane is the one the screen check reads), anywhere else — another
   tmux session or server, no tmux — it is elsewhere. A claude in a stamped
   forestui window that no record covers takes the stamp's session, with a
   stricter "is this Claude" test (no bare `node`);
6. reports **every** process on a session: two are a duplicate, which the
   card flags, and a stopped one (`T`, Ctrl-Z) is live and suspended.

The session card follows: not live offers the launchers; live in a forestui
tab offers **Go to tab** (one per tab, numbered by the status bar's index,
when it runs twice); live elsewhere offers only a disabled **Live
elsewhere** — forestui never switches the user's client to another tmux
session, and never starts a second Claude on a running conversation (the
click-time guard refuses an elsewhere resume outright).

### tmux control mode

Every tmux call after startup travels over one `tmux -C attach-session -E -f
no-output,ignore-size -t <session id>` connection (`services/tmux_control.rs`).
`services::tmux::tmux()` keeps its signature and blocks for the reply — a few
milliseconds — so callers did not change. Rules the protocol imposes:

- **One command per line.** Replies are matched to commands in order (a FIFO
  of waiters; `%begin … 1` marks a reply to us, the attach block carries `0`).
  A line holding `a ; b` produces two reply blocks and desynchronises every
  later reply, so `command_line` quotes each argument separately and newlines
  are stripped before writing.
- **Single-quote every word.** tmux single quotes are wholly literal (no `$`,
  no escapes); a `'` is written as `'"'"'`. `show-options` and
  `display -p '#{option}'` print `$` back as `\$` — `unescape_option` undoes
  that when a value is read to be written again.
- **A reply ends only at its own guard.** tmux does not escape command
  output, and `capture-pane` returns whatever a pane shows — a line reading
  `%end …` included. The parser closes a block only on the `%end`/`%error`
  carrying that block's `%begin` time and number.
- **Attach by session id, with `-E`.** Attaching to a *pane* also makes its
  window the session's current one, so every reconnect would yank the user's
  terminal to forestui's window (verified on tmux 3.4). The id is resolved
  first, preferring the session group's base session (the one
  `destroy-unattached keep-last` spares). Without `-E` the attach copies
  forestui's stale environment into the session — after a `tmux attach -d`
  over a new SSH connection, every window opened later would get a dead
  `SSH_AUTH_SOCK`.
- **The connection is a client.** It appears in `list-clients`; anything that
  reasons about "the terminal the user is in" must skip *forestui's own*
  client, by pid (`own_client_pid`) — not every control client, because
  iTerm2's `tmux -CC` is one with a person behind it (`current_session` and
  the "seen" view both do this). A bare window target resolves against the
  connection's session, so targets that depend on the user's terminal are
  session-qualified (`select_window`).
- **tmux older than 3.2** (no `attach -f`, no `refresh-client -B`) gets no
  connection: `check_version` puts `tmux_control` in legacy mode, where every
  call runs its own process as before, and the agent status is off with a
  one-time notice.
- **It can drop.** `tmux attach -d` detaches every other client, and a grouped
  session closing under it ends it. The app reconnects to `$TMUX_PANE`'s
  session (wherever forestui's window is now) and resends its whole desired
  state; until then `tmux()` answers `None`, exactly as a failed process did.
  A connection that dies within 3s did not really work, so retries back off
  (100ms → 5s) instead of hammering a tmux that refuses the attach. Results a
  background read gathered over an older connection carry its generation
  and are dropped.
- **Anything that runs before `App::on_start`** has no connection yet — that
  is why the window rename moved out of `main` into `on_start`.

Unit tests never connect (the same `cfg!(test)` gate as before).

### Agent status

Each Claude tab shows what its agent is doing (issue #65). The design rule is
that **forestui is the only brain**: the plugin reports, tmux displays, and
`app/agents.rs` decides.

- **Reports.** `heartbeat.sh` maps Claude's hooks to one word in the session's
  heartbeat file (`status`) plus a per-file counter (`seq`) bumped on every
  report, under a `mkdir` lock that records its holder's pid (only a dead
  holder's lock is taken over). Hooks can arrive out of order — a
  `PostToolUse` was seen running after the turn's `Stop` — so "resumed work"
  (`PostToolUse`, `PostToolUseFailure`) only applies over
  `permission`/`question`, and only for the tool that is waiting
  (`waiting_tool`; `PermissionRequest` carries no `tool_use_id` to match).
  Questions arrive through `PermissionRequest`, told apart by
  `tool_name == AskUserQuestion`. A `SessionStart` with `source: compact` is
  a compaction mid-turn and keeps the current status. The JSON is built by
  `jq -n`, never by `printf`.
- **Noticing.** The heartbeat directory and Claude's `sessions/` registry
  are watched (`app/watch.rs`): any change there triggers a live scan,
  re-run right after if one was already in flight (one `stat` a tick only
  when the heartbeat watch is unavailable). Each live claude's exit is
  watched per process (`services/pid_watch.rs`), and tmux pushes window
  switches, closes, client changes and every pane's foreground command.
- **What hooks cannot see.** No hook fires on Esc, on an approval or answer
  (until the tool finishes), or on some denials. While a session is taken to be
  working or waiting, its pane is read once a second (`agent_status::classify`):
  Claude's spinner line above the input box means working; **a pane whose
  content keeps changing also means working** — Claude hides the spinner line
  while it streams text; a still pane with no spinner means the turn ended;
  the input box back while waiting means denied or cancelled. A correction
  holds until the plugin reports something new (a new `seq`). The check reads
  the session's *own pane* (found by walking its process tree), not the window's
  active one; the change digest covers only the text above the input box; and
  for 30s after any report a session that reads as finished is checked too —
  Claude's spinner line (only that, never a merely changing pane) means work
  resumed without a hook.
- **Seen.** A `✓`/`✗` is raised only by a transition to done/error while the
  window is not being looked at (the active window of a session with a real,
  focused client), cleared when it is, and persisted in the window option
  `@forestui_unseen` as `done:<session>`/`error:<session>`, so a restart keeps
  it — for that session only. A session already done when first seen raises
  nothing — a restart must not light up every old session — and a session
  "live elsewhere" never raises one: nobody can be seen looking at it.
- **Displaying.** Managed windows (see "Tab tags") get copies of the user's
  global `window-status-format`/`-current-format` with `#{@forestui_before}`
  / `#{@forestui_after}` (`_active` on the current-tab copy) injected around
  `#W`; every styled piece wraps itself in `#[push-default]`/`#[pop-default]`
  so the user's own style survives it. The icon has no space after it,
  anywhere — in tabs or the outer title — so it moves the text one column at
  most, and in the default position none. The copies follow the global values through `refresh-client -B` subscriptions
  evaluated on forestui's own pane. Its window is **never managed**, even when
  a stamp or heartbeat places a Claude session there — a formatted own window
  would be read back as the user's format and every sync would inject one
  more icon, in its tab and every Claude tab alike (v2.11.1 shipped exactly
  that). A read-back value is also stripped of every reference forestui has
  injected — this release's four and the previous release's
  `#{@forestui_icon}` / `#{@forestui_glyph}` — before use, so no path can
  stack them. There is
  deliberately no pane title line: under tmux Claude's pane title is only its
  session name — the window's name again — so a line on the pane repeated the
  tab and cost a row.
  The outer terminal gets `set-titles` (prefix in `@forestui_outer`) and OSC
  9;4 through passthrough (`allow-passthrough all` on forestui's own pane).
  The title template is `ts::outer_title_format`: the prefix, the forest's
  session name and, with `title_hostname` (on by default), ` (#{host_short})`
  — tmux expands the hostname itself, so it names the machine running tmux,
  and forestui only ever animates the prefix. A changed setting resends the
  template to every session (`outer_format` is diffed like the rest).
  Every option is diffed against what was last sent — starting from
  *unknown*, so a reconnect or a crashed run's frozen spinner is overwritten
  rather than assumed — and on exit untagged windows are handed back
  (`unseen` excepted) while tagged ones only lose their icons. A crashed or
  previous run's leftovers (`@forestui_managed`) are adopted on the next
  start: re-applied if tagged or still a Claude window, cleaned otherwise.
  Killed outright, forestui leaves its last icons in place until it next
  starts.
- **Summaries rotate; one session's icon does not.** A place that stands for
  several sessions — the outer title, a sidebar row with several sessions, a
  collapsed repository — shows every *distinct* indicator in turn
  (`Indicator::rotation`: `!` `?` `✗` `✓` spinner), `ROTATION_MS` (1s) each,
  on a wall-clock slot (`rotation_slot`) so every surface is in step. It used
  to show the most urgent one, and a single unseen `✓` hid every working
  agent. A tmux tab is one window — in practice one session — and keeps
  `most_urgent`. The OSC 9;4 ring follows the same rotation through what is
  in progress only (`ring_shown`): a `✓` slot holds the in-progress state
  before it, so `✓` beside a working agent is a steady spin and `✓` alone is
  no ring. Each state is sent as itself (4 for `!`/`?`, 2 for `✗`) even though
  Windows Terminal draws both as the same filled ring — other terminals and
  the taskbar may not. A 1s rotation of the ring was tried by hand in Windows
  Terminal: no stutter, and re-sending a state does not restart the spin.
- **Outer progress is opt-in by terminal.** A terminal that does not know OSC
  9;4 may show any OSC 9 as a desktop notification, so `agent_terminal_progress`
  defaults to auto: on only when forestui's environment names Windows Terminal
  (`WT_SESSION`), Ghostty or ConEmu. Settings has Auto/On/Off — over SSH the
  environment rarely says, so that is where On is for.
- **Injection is top-level only.** `inject` puts its references around the
  first `#W`/`#{window_name}`/`#{=N:window_name}` at nesting depth 0; inside a
  conditional or comparison they would show on one branch or change what is
  compared. A format with no top-level name gets `before` at its front and
  `after` at its end.
- **Animation.** The frame is derived from the wall clock
  (`agent_status::frame_at`), so every surface shows the same frame; a new
  frame is pushed only while a session forestui displays (in a window on its
  tmux, or owned by a sidebar row) is working — that session's own tab or
  card animates in every slot. A new rotation slot is pushed (and repainted)
  only when some summary has two or more states to rotate through, which
  includes `!` ⇄ `✓` with nothing working. The engine has its own
  50ms tick (`AgentEvent::Tick`) so a 100ms spinner never skips or repeats a
  frame; everything else keeps the 100ms `Tick`.

Claude's process name is its version under the native installer
(`~/.local/share/claude/versions/2.1.337`), so both the hook's walk and
`live::looks_like_claude` accept a bare version and a `claude …` command line.

### Tab tags

Every window forestui opens — Claude (any button), editor, terminal, files —
is named after the worktree alone and stamped, by window id right after
`new-window` returns, with three window options:

- `@forestui_kind` — `claude`, `edit`, `term` or `files`. Names are unique
  **within a kind only**: `edit|repo:wt` and `term|repo:wt` coexist, a second
  Claude window is `repo:wt:2`. Unique across kinds would give Claude
  sessions a `:3` because an editor was open.
- `@forestui_tag` — what the tab draws: `claude`, `yolo`, a custom button's
  `prefix` (the JSON key keeps its old name for config compatibility),
  `edit`, `term`, `files`. Stamped on every open, resumes included, so a
  session resumed with another button shows that button.
- `@forestui_path` — where it was opened. The editor button finds its window
  by kind + path, not by name, so a renamed editor tab is still reused; a
  window called exactly `edit:<worktree>` with no kind (the previous
  release's) counts too, for one release; it is then given a kind and path,
  but no tag — its name already says `edit:`.

Values read back through `list-windows -F` come with every `$` printed as
`\$` — option values and window names alike — so the listing is unescaped
before anything is compared. And because a window forestui opens at the root
of a repository called `forestui` is named exactly `forestui`, the relaunch in
`cli.rs` recognises forestui's own window by its name *and* its missing kind.

The tab reads `<tag><separator><name>`, built by `tmux_status` from
`Piece`s — the same pieces the Settings preview draws, so the two cannot
disagree. Settings (Appearance) has the look: the tag dimmed or not, the icon
`start` / `middle` / `end` (`middle` takes the separator's slot, so the tab's
width never changes — which is why every separator offered is one column
wide, and `:` is not offered), the separator and its colour (yellow, red and
green are the agent states' colours, so they are not offered). On the active
tab the separator and icon are drawn plain. The four settings are strings
validated on load, not serde enums: an unknown value costs only itself. Save
applies the look to every managed window through `agents_sync` alone; nothing
reaches tmux before Save, so Cancel has nothing to undo.

The engine keeps the tag of every window it knows (filled as forestui opens
windows and from the seed at every connect). A tagged window is always
managed, idle or not; an untagged one only while a Claude runs in it. A
`%window-close` notice is **not** proof a window closed — tmux sends one for
every window of a grouped session that closes, though each lives on in the
rest of the group — so a tag is dropped only once a read of the session's
windows shows it gone, and nothing is sent to the window meanwhile (`closing`
— not even a hand-back). The tags also survive a reconnect (clearing them
would draw live tabs untagged until the seed answers), but every one of them
waits in `closing` for the read that follows the seed, which drops the
windows that closed while forestui was not connected. A failed read settles
nothing and lets the waiting windows go on. On exit, tagged windows keep their formats, tag and
separator, and only their icons go: tabs must not drop to identical bare
names while forestui is closed. Under tmux older than 3.2 the tags are
stamped but not drawn.

The plugin under `assets/claude-plugin/` knows nothing of tags and must not
be edited for them: `claude_plugin.rs` compares file digests, so any byte
change marks every install "Outdated". Rename sync is still `#W` only.

### Terminal input modes

forestui asks the terminal for five DEC private modes (`src/terminal.rs`):
mouse buttons, drag, any-motion, SGR coordinates, focus reporting. They are
*terminal* state, not process state, so every way out of the process has to put
them back. `src/terminal.rs` documents the four paths that do — the guard's
`Drop`, a chained panic hook, a signal handler, and OFF-before-ON at startup,
which heals whatever a `SIGKILL`ed run left behind. A mode added to `MODES_ON`
fails a test until `MODES_OFF` covers it too.

Two of the five are optional, because each costs something inside tmux.
`?1003h` (any-motion) is what hover needs; `?1004h` plus tmux's server-wide
`focus-events` is what refresh-on-return needs. tmux cancels a pending prefix
on any key it cannot find in the `prefix` table, and a mouse or focus report is
such a key — so with these modes on, a pointer move or a focus change landing
between the prefix and the next key eats the command. Neither event has a key
name to bind in tmux 3.4, so taking the mode away is the only defence, which is
what `--no-hover` and `--no-focus-events` are. Both must stay in
`self_command`, or the tmux re-exec silently drops them.

`focus-events` is a **server** option: turning it on reaches every session and
client on that server, and it used to stay on long after forestui exited.
`App::release_tmux_options` puts it back. Ownership is recorded in a tmux user
option rather than in memory, so a run that is killed before its cleanup does
not strand the setting forever — the next run adopts it and hands it back. A
user who set the option themselves keeps it, marker absent.

### Claude runs inside a shell, not as the window's command

A tmux window forestui opens for Claude runs the user's shell, interactively,
and Claude is one of its *jobs* — not the window's own process.

That is the whole point. A window whose only process is Claude has nothing
underneath it: Ctrl-C leaves a dead pane, and Claude's own Ctrl-Z suspend stops
the process with no shell left to `fg` it back, so the session is unreachable
and the window gets closed to be rid of it — a lost conversation. With a shell
underneath, both land at a prompt: `fg` resumes a suspended session, the up
arrow restarts an exited one, and nothing has to be thrown away.

The command is **not typed into the window**. It is written into a startup file
that forestui generates and points the shell at, so it is already there when
the shell reads it — nothing to race, nothing to arrive half-read. Each shell
has exactly one such hook, and each hook *replaces* one of the user's own files
rather than adding to it, so the generated file sources the file it displaced:

| shell | pointed at with | replaces, so sources back |
|---|---|---|
| zsh | `ZDOTDIR=<dir>` | `.zshenv` and `.zshrc` |
| bash | `--rcfile <file>` | `.bashrc` |
| sh, dash, ksh, mksh, ash, yash | `ENV=<file>` | whatever `ENV` already named |

The shell is started interactive and non-login, which is exactly what
`$SHELL -ic` gave before, so a Claude window's environment is unchanged from
the build that ran Claude directly. `startup_for` is pure and tested; the file
deletes itself once read, so nothing accumulates in the temp dir.

Three things in the generated file are load-bearing:

- **`set -m`.** Without it a command run from a startup file is not a job:
  bash hands it the shell's own ignored `SIGTSTP`, so Ctrl-Z does nothing at
  all and the window wedges with no way back. zsh already runs interactive
  shells this way; saying so costs nothing and makes the file mean the same
  thing under every shell.
- **The birth stamp goes in ahead of the command**, from inside the window, for
  the reason it always did: the shell starts Claude by itself, so a stamp
  forestui sends after `new-window` returns is a separate tmux call a
  fast-starting Claude can beat to its first hook.
- **The command is pushed into the shell's history** (`print -s`, `history -s`)
  where the shell has a builtin for it. Typing it used to do that for free, and
  after an accidental Ctrl-C the up arrow is the shortest way back. *When* it
  is pushed is load-bearing for zsh: zsh reads `HISTFILE` only after its
  startup files, and Claude runs inside this one, so a line pushed from it
  lands under the whole loaded file — with `share_history`, the up arrow then
  found another window's line and resumed a different conversation. zsh
  pushes from a one-shot `precmd` hook instead, at the first prompt after
  Claude exits or is suspended. bash reads its history before the rc file and
  needs no hook. `the_remembered_line_is_the_newest_history_entry` drives both
  real shells to hold this.

A shell with no hook we have tested — fish, nushell — falls back to typing the
line into a plain shell with `send-keys`. That path is a real fallback, not a
leftover: it needs no per-shell knowledge at all. Its one weakness is why it is
not the default — keystrokes sent before the shell is ready wait in the
terminal for it, and a startup that *consumes* input (zsh-newuser-install in a
bare `HOME` is a real example) eats them. Because it is keystrokes, the line
must be one line of text: `send-keys -l` sends literal characters and `Enter`
is a separate key name, which is why it is two calls.

Either way the line itself is built by `claude_command_line` and stripped of
control characters by `single_line`. A newline in a window name would be an
Enter key on one path and a second line of the startup file on the other — and
window names come from session titles, which a repository's own
`.claude/settings.json` can set.

The cost of all this is that the window no longer closes when Claude exits; it
drops to a prompt, like any other terminal. That is the trade, and it is the
right way round.

### Self-update
forestui keeps itself current the way the Python build did — automatically, on
launch — but never on the UI thread. `App::check_for_update` spawns the check
once the terminal is up and sends its verdict back as `AppEvent::UpdateChecked`.
Success is **not a toast**: once the new version is in place,
`App::pending_update` is set and the title bar reads
`forestui v<current> (v<new> ready — restart to update)` for the rest of the
run — the running process *is* the old build until it exits, so the notice
stays true until then, and a toast would time out while the user looked
elsewhere. A too-narrow bar gets the compact `(v<new> — restart)`, and one too
narrow even for that drops the running version rather than clip "restart". An
instance whose binary another instance already replaced (Linux reports
`<exe> (deleted)`) counts as installed too. A `cargo install` build, which does
not replace itself, marks the title `(v<new> available — cargo install
forestui)` instead; that one returns on every launch until the user updates. Network failures (offline, a download that dropped, a
release whose assets have not finished uploading) stay silent and retry next
launch. Only a *persistent local* failure — an unwritable install dir — shows
an error notification, and is remembered for an hour in
`~/.config/forestui/latest_version_check.json` (`install_failed`) so the
multi-MB download is not re-spent on every launch while it would fail
identically. That memo is the *only* thing that file now holds, and the only
state that survives a launch.

What it does depends on how the binary got there:

- **From a GitHub release** — built with `--features binary-release`, so it
  downloads the asset for its platform, verifies it against the published
  `.sha256` (no checksum, no update — release assets **must** ship their
  checksums), and atomically swaps it over `current_exe()` via the same
  fsync-then-rename writer the config files use. Replacing the file under a
  running process is safe on Unix; the new build takes effect on the next
  launch.
- **From `cargo install`** — the feature is off, so it only reports that a newer
  version exists. Recompiling a crate underneath a running TUI is not something
  to do unasked.
- **From source** (version `0.0.0`) — nothing at all, which is what stops
  `cargo run` in a checkout from overwriting itself.

**The version lookup is not cached.** GitHub is asked on every launch, so a
release reaches the user the next time they open forestui rather than whenever
a TTL happened to lapse — the check is already off the UI thread, so nobody
waits on the round trip. The corollary is that a failed lookup has nothing to
fall back on, which is the point: there is no remembered version to act on, so
offline is silence rather than a doomed download or a nag.
`--no-self-update` skips the check entirely.

`release_asset_url` must keep producing `forestui_<os>_<arch>`, matching
`install.sh` and the release workflow. Drift there is a silent 404 on every
update, which is why a test asserts the shape.

### Workspaces

A **workspace** (issue #74) is a plain folder — usually holding several
repositories — tracked for running agents in, and shown as a **tree**:
workspace › the git repositories directly inside it › their worktrees. The
workspace itself is a separate type, `models::Workspace { id, name, path }`,
in its own `workspaces` list of `.forestui-config.json`, and deliberately
**not** a flag on `Repository`: every function that takes a `Repository`
assumes git, and none of them can be handed a workspace. The repositories
inside it, on the other hand, are ordinary `Repository` entries — worktrees,
Git Pull, issues, agent status and all — so all the per-repository machinery
(worktree scans, git-dir watches, epochs, in-flight sets) serves them as is.
`Selection` is an enum (`None`, `Repository`, `Worktree`, `Workspace`); it is
not persisted, so its shape is free.

- **Membership is derived, never stored.** A repository belongs to the
  workspace whose folder is its folder's parent (`AppState::workspace_of`,
  lexical so drawing can ask freely). The workspace's child scan
  (`workspaces::child_repositories`, off the loop) lists the direct children
  holding `.git`, and its fold (`adopt_workspace_children`, on the loop — the
  config's single writer) tracks a new one, moves a top-level repository
  that is the same folder under another spelling (a symlink) instead of
  tracking it twice, and **hides** one that went away
  (`AppState::hidden_repositories`, runtime only) — never untracks it, so it
  returns with its worktree names. Plain subfolders and deeper repositories
  get no node. Removing a workspace untracks every repository inside it
  (and drops their pins); folders, worktrees and windows are never touched.
- **Adding.** One modal under `a`, and the path decides the kind: a folder
  with `.git` can only be a repository, any other directory only a workspace.
  A workspace gets a Name field that follows the folder name until edited;
  names may not repeat a tracked repository's or workspace's, and no path —
  compared resolved — may be tracked twice. A repository directly inside a
  tracked workspace is refused as `Part of workspace '<name>'` (checked before
  "Already tracked", since the scan has usually tracked it already); adding a
  workspace absorbs the top-level repositories inside it.
- **The workspace pane** is the Claude half of a repository's, built by
  `workspace()` in the content walk: header with "N repositories inside",
  LOCATION, OPEN IN, CLAUDE, RECENT SESSIONS, MANAGE. New windows open in the
  selected node's own folder (`App::launch_dir`) — the workspace's root here;
  to start inside a repository, select its node. A repository inside a
  workspace gets today's repository pane plus a `Workspace:` line, and no
  MANAGE: it is untracked only with its workspace, so `d` is hidden there.
- **Names and folders.** Windows are `acme`, `acme:api`, `acme:api:<wt>`, and
  `acme:<relative path>` for any other folder inside (`AppState::
  repository_label`, `tmux_window_name`). A repository inside a workspace
  creates its worktrees in `<forest>/<workspace>/<repo>/<name>`
  (`AppState::worktree_parent`), so two workspaces' `api` never share one.
- **Sessions are the whole tree.** The workspace lists every transcript
  recorded at or below its folder (folders whose name extends its slug, kept
  only when the recorded `cwd` is inside, with a `/` boundary) **plus** every
  session in its repositories' worktrees, which live outside it
  (`claude_session::get_sessions_tree_with_pins`; each folder through its
  own fingerprint cache, and those worktrees' session folders join the watch
  while it is selected). Cards say where they ran (`in api/`, `in api:feat`,
  `App::session_subdir`). A resume starts in the folder the session was
  started in (`App::session_home`); refresh, rename and delete use
  `App::session_scope` — the `_under` lookups for a folder inside the
  workspace, the worktree's own for a worktree session.
- **Live status is multi-owner.** A session counts for the deepest tracked
  repository or worktree holding it *and* for its workspace — by path for
  folders inside it, by membership for its repositories' worktrees — so the
  workspace row summarizes its whole tree, folded or not. The outer summary
  stays per session.
- **A missing folder hides the row** (`AppState::hidden_workspaces`, runtime
  only) with its whole subtree, and keeps the entry; the row returns when the
  folder does.
- **The footer** hides keys that do not apply to the selected kind
  (`keys::binding_applies`, `AppState::selection_kind` — which tells a
  repository inside a workspace apart), and a hidden key typed does nothing.
  `d` reads "Remove" on a repository or workspace (it only stops tracking —
  the folder is never touched) and "Delete" on a worktree (it deletes files).
- **The divider is draggable.** The sidebar's right border is a hit target
  (`HitTarget::Divider`): a press starts a drag, motion resizes live, the
  release saves `sidebar_width` to `settings.json` once, and a second press
  within 400ms puts the default (35) back. The width is clamped where it is
  drawn (`ui::sidebar_width_for`: at least 20, at most half the body), so a
  narrow terminal draws it narrower without forgetting the choice.

### Multi-Forest Support
The forest directory is a CLI argument, not a setting:

```bash
forestui ~/forest      # default
forestui ~/work        # different forest
```

Each forest has its own `.forestui-config.json` state file. Note that the
worktree *list* under a repository is reconciled from `git worktree list`,
which knows nothing about forests: tracking the same repository in two
forests shows the same worktrees in both, and removing one removes it for
both. Forests separate which *repositories* you look at, not worktree
ownership — git owns that.

### Config Compatibility
forestui updates itself on launch, so the builds that matter are the newest
release and the one before it (`n-1`) — the Python build is history, not a
constraint. `.forestui-config.json` and `~/.config/forestui/settings.json` must
load in both directions across that one-release gap:

- **Add** fields with a `#[serde(default)]` (or `default = "…"`), so a file
  written by `n-1` loads here. `n-1` ignores the key it does not know — and
  drops it on its next save, so a new field's default must be a value that
  is fine to fall back to.
- **Remove** a field by deleting it: unknown keys are ignored on load
  (never add `deny_unknown_fields`) and vanish on the next save.
- **Rename** a field only across two releases, reading both names in the
  first, or `n-1` and `n` silently lose the value to each other.

Partial files load cleanly because every field is defaulted.

Both files are written via `util::write_atomically` (sibling temp file +
rename). A corrupt config deliberately loads as *empty* state so a bad byte
never blocks startup — which is exactly why the write itself must never be
able to produce a torn file.

### Coexistence with forest (macOS)
- forestui uses `.forestui-config.json`
- forest uses `.forest-config.json`
- Both can share the same `~/forest` directory safely

## Common Tasks

### Adding a New Service
1. Create `src/services/myservice.rs`
2. Add `pub mod myservice;` to `src/services/mod.rs`
3. Expose free functions; keep any shared state in a module-private `OnceLock`

### Adding a Detail-Pane Action
1. Add a variant to `Action` in `src/app/detail.rs`
2. Emit a `ControlSpec` for it from the content walk in `src/app/detail.rs`
   (`repository()` / `worktree()` / their sections) — the item list and the
   rendering both derive from that one walk, so there is no second place to
   keep in sync
3. Handle it in `App::run_action` in `src/app/actions.rs`
4. If it needs a new visual shape (not a boxed control), add a `DetailNode`
   variant and render it in `render_node` in `src/ui/detail.rs`

### Adding a Key Binding
1. Add it to `BINDINGS` in `src/app/keys.rs` — the footer renders this table
   and is the app's *only* key-discovery surface (there is no help screen; the
   `?` toast was removed with issue #30). Say in `binding_applies` which kinds
   of selection it applies to: the footer shows, and `run_binding` honours,
   only those. A test asserts the footer fits 140 columns for the widest kind
   (a worktree, which shows every key), so a new entry means shortening a
   label somewhere; entries that do not fit a narrower terminal clip from the
   right and lose their click target
2. Handle the key in the `handle_key` match in the same file

### Adding a Modal
1. Add the state struct and its `handle_key` to `src/modal.rs`, declaring a
   `FOCUS_*` constant per control — the constants are the contract the
   renderer uses too
2. Add a variant to the `Modal` enum and wire it into `handle_key` / `tick`
3. Render it in `src/ui/modals.rs`
4. If it returns a value, add a `ModalResult` variant and handle it in
   `App::apply_modal_result`

### Adding a New CLI Option
1. Add the field to `Args` in `src/cli.rs`
2. Carry it through `self_command` so the tmux re-exec preserves it
3. Handle it in `main`

### Modifying Settings
1. Update `Settings` in `src/models.rs` (keep `#[serde(default)]`)
2. Update `SettingsModal` in `src/modal.rs` and its rendering in `src/ui/modals.rs`.
   Settings is tabbed (`SettingsTab`: General, Appearance, Claude, Terminal):
   put the control on the tab it belongs to — add its `FOCUS_*` constant to
   that tab's `SettingsTab::controls` and draw it in that tab's
   `settings_<tab>` renderer, in the same order. Never share a row between
   unrelated settings to save space; every page has `SETTINGS_PAGE_ROWS`, the
   tallest page's height, and raising it is the honest fix.
3. Settings are persisted to `~/.config/forestui/settings.json`
4. A setting with no control in the dialog — `sidebar_width`, set by dragging
   the divider — must still be carried through `SettingsModal` (read in
   `new`, written back in `to_settings`), or saving the dialog resets it.
   Code that saves one outside the dialog skips the write under `cfg!(test)`:
   unit tests must never touch the real settings file.

## Testing

Unit tests live beside the code in `#[cfg(test)] mod tests` and run with
`make test`. Async code uses `#[tokio::test]`. Rendering is tested against
`ratatui::backend::TestBackend`, which renders into an in-memory buffer you can
assert on.

**Terminal handover:** `scripts/terminal-modes-probe.py` runs the built binary
on a private pty, kills it every way that used to leak the input modes, and
asserts the reset arrived — plus that raw mode and the alternate screen were
undone and the exit status still reports the signal. Unit tests can pin the
mode strings and the guard's `Drop`; only a real terminal can show what a
signal handler actually emitted. Run it after touching `src/terminal.rs`; it
isolates itself (own forest, own `TMUX_TMPDIR`) and cleans up.

**Hands-on sandbox:** `scripts/sandbox.sh` is how a developer tries the
current checkout by hand — real tmux, real Claude sessions, their own tmux
look — while their real forestui keeps running. Run from a terminal tab
**outside tmux**, it builds the checkout and starts it on a private tmux
server (`TMUX_TMPDIR`), a private `HOME` and a private Claude config holding
only the login and a copy of the global Claude state, with a throwaway forest
(a demo repository with two worktrees, or clones of real ones via
`--repo <path>`, repeatable; plus a demo workspace `acme` holding two
repositories and a plain folder, or a real one staged via `--workspace <path>`,
repeatable, its repositories cloned). Every repository and worktree it starts with is pre-trusted in Claude (a
worktree created during testing asks once, as it would anywhere), the
user's `~/.tmux.conf` and git identity are copied in, their shell dotfiles are
kept out, and Remote Control is off. The login is a long-lived token when
`~/.config/forestui-dev/sandbox-oauth-token` exists (only the token
`claude setup-token` prints, mode 600 — kept outside `~/.config/forestui` so removing forestui's
config keeps it): handed to Claude as `CLAUDE_CODE_OAUTH_TOKEN`, it has no
refresh token, so nothing in the sandbox can rotate the real login. Without
it, `~/.claude/.credentials.json` is copied, with that risk. The checkout's
forestui installs its own plugin by itself (`FORESTUI_PLUGIN_AUTO_INSTALL`).
Detaching or closing the tab deletes everything; if another terminal is still attached it says so and prints the
`--cleanup <dir>` command instead.

Suggest it whenever a change needs judging by eye or by feel — layout, colours,
timing, anything involving Claude — and the user wants to try it themselves.

**Every new feature asks whether the sandbox should stage it.** The sandbox
is how a change gets tried by hand, so a feature it cannot reach — because
its default scene holds nothing that exercises it — goes untested by the
person reviewing it. When adding a feature, consider whether
`scripts/sandbox.sh` should stage something for it: a fixture in the default
scene (the demo workspace `acme`, with a repository that has a worktree, was
added this way for issue #74), or a flag to bring in a real one
(`--repo`, `--workspace`). Keep the default scene the one a plain
`scripts/sandbox.sh` shows, so a reviewer who never passes flags still sees
the new feature. If the answer is no, say why in the PR.

**It is also how *you* test against a real Claude.** Every real-Claude
acceptance run of the agent status (issue #65) was this script driven inside a
`tu` session — the stubbed fixtures cannot show hook timing, dialogs or the
spinner line. The `test-forestui` skill has the full recipe ("Real Claude
sessions"); the rules that keep it away from the user's live forestui:

- launch it inside `tu`, never from your own shell, and **strip every
  `CLAUDE_*` variable** first — this session's own would leak into the
  sandbox's Claude;
- extra terminals join it with `tu run --env TMUX_TMPDIR=<sandbox>/tmux
  --env HOME=<sandbox>/home …`; any tmux command is typed *inside* such a tu
  session, never run from Bash;
- record the sandbox path the run prints and clean up with
  `scripts/sandbox.sh --cleanup <that path>` (`tu kill` is SIGKILL, so the
  script's own cleanup does not run) — **never a glob of
  `/tmp/fui-sandbox.*`**: the user may be testing in another one.

**README screenshot:** `scripts/readme-screenshot.sh` regenerates
`doc/screenshot_small.png`. It stages a fixed scene — generic repositories and
worktrees, earlier sessions on the cards, and a stub `claude` per window that
writes the heartbeat and transcript a real session would and then holds one
agent state each (working, permission, question, finished and failed while
out of sight) — on a private tmux server under `tu`, with a neutral tmux theme
(no hostname, no clock), drawn with tu's own fonts — tu 1.6.0 or newer, which
draws the spinner glyphs; the script refuses an older one — then removes all
of it. Run it after a visible UI change and commit the PNG with the change.

**Visual/behavioural verification:** forestui is a TUI app — lint, typecheck and
unit tests alone cannot catch visual bugs, wrong window names, broken
interactions, or UI regressions. Use the `test-forestui` skill to drive forestui
in a headless terminal with `tu` and verify the change works. Do this
proactively, not only when asked.

`doc/rust-rewrite/TU_USECASES.md` is the acceptance playbook: 115 numbered
scenarios with exact keystrokes and expected output. The P0 cases are the
regression suite — run the relevant ones after any behavioural change.

UC-53–70 (except the retired UC-59), the flow cases UC-78–84/86, the
guards UC-90/96, the tab-tag cases UC-99–102 and the workspace cases
UC-103–115 are automated —
frames plus on-disk assertions (`ASSERTIONS.txt`). Capture a build and compare
two builds with:

```bash
scripts/tu-sweep.sh rust ./target/release/forestui
scripts/tu-compare.sh rust python
scripts/tu-composite.sh rust python   # side-by-side PNGs, one per case
```

The committed `baseline/python/` frames are a **frozen reference**, captured
from the installed 1.3.0 release (the build users actually ran). That release
is no longer installed here, so treat those frames as read-only history:
re-sweep `rust` freely, never regenerate `python`. `tu-compare.sh` works from
the committed frames; `tu-composite.sh` needs PNGs from a live sweep of both
builds, which the Python side can no longer produce.

Each case writes a normalised text frame to
`doc/rust-rewrite/baseline/<build>/` (committed — this is the diffable
baseline) and a PNG to `doc/rust-rewrite/screenshots/<build>/` (gitignored,
for eyeballing colour and focus). After a UI change, re-run the sweep and
review the frame diff: an unexpected change there is a regression, an expected
one needs the baseline refreshed in the same commit.

**Text frames alone are not enough.** Colour, focus rings and selection
highlights exist only in the pixels — a button that lost its accent renders an
identical frame. `tu-composite.sh` pairs the two builds' PNGs per case so those
differences are visible rather than inferred; read the composites after any
change to `theme.rs` or a renderer.

A sweep that does not exercise a section will happily report parity for it.
UC-96 guards against that specifically: it captures the repository pane at full
height and asserts that sessions and issues actually rendered and that no
section fell back to its empty state. Keep that guard honest when adding cases.

The harness waits on screen conditions, never fixed sleeps — Textual repaints
far slower than ratatui, and fixed sleeps produced false mismatches. Anything
added to the sweep must use `await <regex>`.

All of the below runs under the isolation rule at the top of this file: tmux
is driven through `tu` with `TMUX_TMPDIR`, never directly.

Note that `ensure_tmux` re-executes the binary, so for `tu` runs you must
build first and pass the built binary's path as the sweep's command argument
(e.g. `scripts/tu-sweep.sh rust ./target/release/forestui`) — `cargo run` does
not work under `tu`. Pass an absolute path when the tu session's working
directory is not the repo. Run only one tu-driving script at a time:
concurrent drivers corrupt each other's sessions.

## Versioning

Version is `0.0.0` in source (`Cargo.toml` and `cli::VERSION`). Real versions
are derived from git tags at release time by the release workflow.

Running from source shows version `0.0.0` and auto-enables dev mode, which gives
the tmux window a timestamped name (`forestui-dev-HHMM`) so a dev instance never
collides with a real one.

### Development

**Always work from a git worktree on its own branch — never edit files in the
main checkout, and never commit to `main` directly.** Before writing any code:

```bash
git fetch && git worktree add -b <branch> ../forestui-<topic> origin/main
```

and do all edits, builds and commits inside that worktree. The main checkout
stays on a clean `main`, so nothing half-done leaks into it and several tasks
can be in flight at once. Remove the worktree once its PR is merged.

1. Create a branch (in a worktree, as above), make changes
2. **Always run `make check` before committing, pushing, or opening a PR.** Do
   not push code that fails formatting, clippy, or tests — fix issues first.
3. Open a PR and merge to `main`

### Releasing

```bash
gh release create v0.10.0 --generate-notes
```

This triggers the release workflow, which stamps the version from the tag,
builds the static musl binaries for Linux (x86_64, aarch64) and the macOS
Apple-silicon binary, attaches them to the release with their checksums, and
publishes to crates.io.

## Git Commits

- Do NOT include `Co-Authored-By` attribution
- Do NOT include "Generated with Claude Code" footer
- Write clear, concise commit messages

## References

- [forest (macOS)](https://github.com/ricwo/forest) - Original inspiration
- [ratatui Documentation](https://ratatui.rs)
- [crossterm Documentation](https://docs.rs/crossterm)
- [tokio Documentation](https://tokio.rs)
