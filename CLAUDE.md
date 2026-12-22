# CLAUDE.md

Rules for working on forestui: a terminal UI for git worktrees and the Claude
sessions running in them, in Rust with ratatui, inside tmux.

This file holds rules, not descriptions. The code and its comments describe the
code. Add a line only if someone who had read the relevant code would still get
it wrong, and keep the file under 8 KB.

## Never touch the live tmux

You are very likely running inside the developer's own forestui, in a tmux server
that holds their open editors, shells and Claude sessions, this one included. A
bare `tmux` command reaches that server.

- **Never run `tmux` from a shell.** Not to look, not to list, not once, not with
  `-L`, not to try something from the manual.
- Drive tmux only through `tu`, with `TMUX_TMPDIR` pointed at a throwaway folder.
- Load the `test-forestui` skill before anything that involves tmux, testing or
  not. It has the exact recipe.
- Clean up only sandboxes and sessions you created. Never a glob over `/tmp`: the
  developer may be testing in one.

## Commands

```bash
make check          # format, clippy, types, tests: before every commit
make check-shipped  # the same with the release's features; it compiles more code
make format
```

## Workflow

- Work in a git worktree on its own branch from a fresh `origin/main`, never in
  the main checkout, and never commit to `main`.
- Commits and PRs: clear and short, no `Co-Authored-By`, no "Generated with"
  footer.
- The version in the source is `0.0.0`. A release is a tag:
  `gh release create vX.Y.Z --generate-notes`. The workflow stamps the version and
  builds the binaries, their checksums and the crate. Running copies update
  themselves on the next launch, so a release reaches people within hours.

## Verifying a change

Unit tests cannot see a wrong color, a lost focus ring, a badly named tab or a
frozen screen. After any visible or behavioral change, run the real thing
unprompted:

- **By hand with `tu`**, following the `test-forestui` skill. Build first and drive
  the binary by its absolute path; `cargo run` does not work there.
- **`scripts/tu-sweep.sh main <binary>`** replays the cases in
  `doc/acceptance/PLAYBOOK.md` and rewrites the committed frames. An unexplained
  difference is a regression. Compare PNGs too: color and focus are not in the
  text. One tu-driving script at a time.
- **`scripts/sandbox.sh`** runs real Claude sessions in isolation. Use it for
  anything that depends on what Claude does, and suggest it when the developer
  should judge by eye. If its demo scene does not exercise a new feature, add to
  the scene.
- **`scripts/terminal-modes-probe.py <binary>`** after touching `src/terminal.rs`.
- **`scripts/readme-screenshot.sh`** after a visible change.

## Rules that span files

**State and the event loop**

- Never block the event loop: git, `gh`, tmux and folder scans run off it and
  come back as an `AppEvent`.
- `settings.json` is shared by every running forestui. Change a setting only through
  `App::change_settings`, which saves that change on top of what the file says now,
  and never assume a setting keeps its value.
- The main loop is the only writer of the config files. Tasks send results as
  data; the fold saves them, and announces success only once they are saved.
- Results arrive late. Drop one whose selection has moved on, whose repository
  has changed since (its epoch), or whose worktree is still being renamed or
  removed. A new flow that changes worktrees must take part in all of that.
- "Could not tell" is never "none". A failed scan keeps what is known; a failed
  check starts and deletes nothing.
- No timers for folder checks: folders are watched. A request that arrives during
  a scan is queued, never dropped, or the last change of a burst is lost.
- A tick must earn its repaint. Anything animated marks the frame dirty itself;
  anything unchanged must not.

- Changing what a config file holds means adding a migration (which bumps its
  version) and a sample file: `services/config_file.rs`.

**Screen**

- The detail pane has one content walk (`app/detail.rs`), used for both drawing
  and focus. Add a control there and nowhere else.
- Activation uses what was drawn, never a list derived again: an event may have
  changed it since the frame the user acted on.
- A control without a recorded hit area is dead to the mouse.
- Colors come from `theme.rs`.
- The footer is the only list of keys. A key missing from it does not exist for
  the user (`K`/`J` on a pinned card are the one exception).

**Claude and tmux**

- A running process is the only proof that a session is live. Files say which
  session a process runs, never that it runs.
- A turn that ended is not a session that is free: its agents may still run, or a
  `/goal` may go on with no event. Claude's own record says when it is free; the
  hooks only say what it is doing (`services/live_state.rs`).
- Never start a second Claude on a running conversation: they would fork it.
- Window and session names are untrusted text that reaches a shell; a repository
  can set them. Quote them literally, and never parse them.
- Any changed byte under `assets/claude-plugin/` makes forestui reinstall the
  plugin on every machine. Change it only on purpose.

**Tests**

- Unit tests never reach the real tmux, home folder or settings: code that would
  is skipped under `cfg!(test)`.

## Code

- No `unwrap()` or `expect()` on anything that can fail at runtime. What reaches
  the user is a notification, not a panic, and nothing in a config file may stop
  forestui from starting.
- Comments say why, not what.
- Modules depend one way: base types and `models`, then `services`, `state`,
  `event`, `modal`, `app`, `ui`, `cli`. `tests/module_layers.rs` holds the exact
  order and fails when it is broken.
