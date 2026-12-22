---
name: test-forestui
description: Use tu to visually drive and test forestui in headless terminals — with stubbed tools, or with REAL Claude sessions through scripts/sandbox.sh. Invoke PROACTIVELY when fixing behavioral/visual bugs or developing new features — don't wait to be asked. Lint and typecheck can't catch UI regressions, wrong window names, or broken interactions. ALSO load this before running ANY tmux command for ANY reason — including work that is not testing at all: exploring how a tmux option, hook or format behaves, reproducing something from the tmux docs, checking what a command does, or a one-off spike. The isolation recipe lives here, and a bare tmux command reaches the user's own live forestui session.
allowed-tools: Bash, Read
argument-hint: "[what to test or verify]"
---

# Self-drive forestui with `tu`

You can launch, see, and interact with forestui in headless virtual terminals
using `tu` (terminal-use). This gives you the ability to visually verify your
own code changes without the user needing to test manually.

Use this whenever you're developing forestui and want to confirm your changes
work. Design your own test approach based on what you changed — there is no
fixed test suite. You are the tester.

## FIRST: bootstrap context

Before doing ANYTHING else, run these two commands and read their output.
Do NOT skip. Do NOT proceed until both are in context.

```bash
tu usage
```
```bash
cat ~/.tmux.conf 2>/dev/null || echo "NO_TMUX_CONF"
```

From `tu usage`: learn all commands, key syntax, wait conditions.
From `.tmux.conf`: learn the user's tmux prefix and all keybindings.
Translate tmux bind syntax to `tu press` key names yourself from these two sources.
If no `.tmux.conf`: defaults are prefix `Ctrl+B`, next `Ctrl+B n`, prev `Ctrl+B p`.

## How to launch forestui

**Build first.** forestui is a Rust binary and `ensure_tmux` re-executes it, so
you must drive the built executable, not `cargo run`:

```bash
export PATH="$HOME/.cargo/bin:$PATH"
cargo build            # in the project root
FUI_CMD=<project-root>/target/debug/forestui
```

**NEVER launch forestui or any tmux command without `TMUX_TMPDIR` isolation.**
**NEVER call `tmux` directly from Bash** — not even with `TMUX_TMPDIR` set. The
user is likely running their own tmux/forestui session right now. Any direct
`tmux` call risks connecting to (and corrupting) their live session. ALL
interaction with the test tmux must go through `tu` commands.

```bash
FUI_TEST_DIR=$(mktemp -d)

tu run --name fui --env TMUX_TMPDIR=$FUI_TEST_DIR \
  --cwd <project-root> -- env -u TMUX $FUI_CMD

tu wait --name fui --text "forestui" --timeout 15000
```

Pass a throwaway forest directory as an argument (`$FUI_CMD /tmp/some-forest`)
so tests never touch the user's real `~/forest`.

### When you need to detach and reattach

If your test involves detaching from tmux and re-running `forestui` (e.g.,
testing reattach behavior), do NOT launch forestui directly as the `tu` process.
Instead, launch a **bash shell** inside `tu` and run forestui from it. This way,
when tmux detaches, bash gets its prompt back and you can run forestui again:

```bash
tu run --name fui --env TMUX_TMPDIR=$FUI_TEST_DIR \
  --cwd <project-root> -- env -u TMUX bash -l

# Wait for bash prompt, then start forestui
tu wait --name fui --text "\\$" --timeout 5000
tu type --name fui "$FUI_CMD"
tu press --name fui Enter

# ... do your test, detach with Ctrl+A d ...
# After detach, bash prompt returns. Run forestui again:
tu wait --name fui --text "\\$" --timeout 5000
tu type --name fui "$FUI_CMD"
tu press --name fui Enter
```

Why: `cli::ensure_tmux` replaces the process with `tmux attach-session`. If
forestui IS the `tu` process, detaching kills the tu session (no shell to
return to).

Need multiple terminals (e.g., testing grouped sessions)? Use the same
`TMUX_TMPDIR` so they share the same isolated tmux server:

```bash
tu run --name fui-a --env TMUX_TMPDIR=$FUI_TEST_DIR \
  --cwd <project-root> -- env -u TMUX $FUI_CMD
tu run --name fui-b --env TMUX_TMPDIR=$FUI_TEST_DIR \
  --cwd <project-root> -- env -u TMUX $FUI_CMD
```

## How to see the screen

**ALWAYS use PNG mode for screenshots.** Plain text loses colors, highlights, and
styling — you can't tell which tmux window is active, what's selected, or see
UI state like notifications. PNG gives you the real terminal with full color.

```bash
tu screenshot --name fui --png -o /tmp/fui-shot.png   # then Read the file to see it
tu scrollback --name fui                               # if content scrolled off
```

Use the Read tool on the PNG to visually inspect it. The status bar is at the
bottom — look for the orange-highlighted active window to know which window
each session is viewing.

## How to interact

### forestui hotkeys (direct, no tmux prefix)

`e` editor, `t` terminal, `o` files (mc), `n` claude, `y` yolo claude,
`a` add repo, `w` add worktree, `q` quit, `h` archive toggle, `A` show/hide the
archived section, `d` delete, `s` settings, `r` refresh,
`Tab` switch focus between sidebar and detail pane,
`Up`/`Down` navigate the focused pane, `Enter` select or activate.

Every control is reached with `Tab` to the detail pane, then `Up`/`Down` to the
control, then `Enter` — or clicked: `tu mouse click --name fui --on-text "Terminal"`. In modals,
`Tab`/`Shift+Tab` move between fields, `Enter` activates, `Esc` cancels;
confirmations also take `y`/`n`.

### tmux navigation

Use the bindings from `.tmux.conf`. Translate to `tu press` yourself.

**Gotcha — renaming windows.** Check `.tmux.conf` for the rename-window binding.
If it uses `command-prompt -I "#W"`, the prompt is pre-filled with the current
window name — press `Ctrl+U` to clear before typing. If it uses
`command-prompt` without `-I`, the prompt starts empty and you can type directly.

### Text input

```bash
tu type --name fui "text"       # literal text
tu press --name fui Enter       # keystrokes
tu paste --name fui "text"      # bracketed paste
```

## How to verify

Screenshot, read, assert. Design checks based on what you changed:

- **UI change?** Screenshot and check the relevant region.
- **New window?** Check the status bar for the expected window name.
- **Multi-terminal behavior?** Launch two instances, act in one, screenshot both.
- **Key binding?** Press it, screenshot, confirm the expected result.
- **Error case?** Trigger it, screenshot, check for error message or correct state.

Use `tu wait --text "pattern"` when you know what to expect.
Use `sleep 1` after tmux window changes.

## Cleanup

ALWAYS clean up when done:

```bash
tu kill --name fui 2>/dev/null
tu kill --name fui-a 2>/dev/null
tu kill --name fui-b 2>/dev/null
rm -rf $FUI_TEST_DIR
```

## Tips

- `tu wait --text "pattern" --timeout 10000` is better than `sleep`
- `tu status --name fui` to check if a session is alive
- `tu list` to see all active sessions
- If something looks wrong, screenshot FIRST before retrying
- The active tmux window isn't visually distinct in plain text screenshots,
  but the first line of content tells you what's displayed

## Real Claude sessions: drive `scripts/sandbox.sh` under tu

The recipe above stubs `claude`. When the change depends on what a *real*
Claude does — hook timing, permission/question dialogs, the spinner line,
transcripts, `/rename`, anything in the agent status — drive the repo's
hands-on sandbox instead. It is the same script the user runs by hand, and it
isolates everything: its own tmux server, `HOME` and Claude config (only the
user's login comes in), a throwaway forest, the user's `~/.tmux.conf`.

**The login.** When `~/.config/forestui-dev/sandbox-oauth-token` exists (only
the token `claude setup-token` prints, mode 600), the sandbox gives Claude that
token as `CLAUDE_CODE_OAUTH_TOKEN` and copies no credentials: it runs on the
user's subscription and cannot refresh, so it can never rotate the user's
real login. Without it, `~/.claude/.credentials.json` is copied, and a
sandbox Claude that refreshes it may log the user's real sessions out — ask
before running real Claude turns that way. The checkout's forestui installs
its own plugin version by itself on start (the "Claude integration
installed" notification), exactly as a release would.
The user's live tmux, their running forestui and their `~/.claude` are never
reachable from it.

**Launch** — strip every `CLAUDE_*` variable first: this session's own
(`CLAUDE_CODE_SESSION_ID`, the messaging socket, …) would leak into the
sandbox's Claude, which then adopts *this* conversation's title and can talk
to this session.

```bash
cd <worktree>
tu run --name sbx --size 160x45 --cwd "$PWD" -- env -u TMUX -u TMUX_PANE bash -c \
  'for v in $(env | grep -o "^\(CLAUDE[A-Z_]*\|AI_AGENT\)="); do unset ${v%=}; done;
   exec bash scripts/sandbox.sh'          # or: scripts/sandbox.sh --repo <path>
tu wait --name sbx --text "MAIN REPOSITORY|failed at line" --timeout 240000
# Remember THIS run's sandbox — every later step and the cleanup use it.
SBX=$(tu scrollback --name sbx | grep -o "/tmp/fui-sandbox\.[A-Za-z0-9]*" | head -1)
```

**Inside it:**

- The **prefix is the user's** (their `~/.tmux.conf` is copied in) — read it
  as the bootstrap step says; for Cadu it is `Ctrl+A`, not the fixtures'
  `Ctrl+B`. Their `base-index` applies too.
- The **first prompt** in the sandbox's fresh Claude config is often eaten by
  first-run notices (and can even restart the session under a new id): send a
  warm-up prompt and wait before the one you are testing.
- The user's Claude config may carry **vim mode**: the first `Escape` only
  leaves insert mode; interrupting a turn takes a second one, and typing
  after an interrupt needs `i` first.
- Claude starts in the user's default **permission mode** (often auto, which
  shows no permission dialogs); `Shift+Tab` cycles to manual. Bash inside the
  project often runs without asking — use a path outside it (`mkdir -p
  /tmp/x`) to force a dialog.
- Keep turns cheap: ask for short replies; long essays only when you need a
  turn that streams for a while.
- **State on disk** (read-only, never edit): heartbeats in
  `$SBX/home/.config/forestui/live/*.json`, settings in
  `$SBX/home/.config/forestui/settings.json`, transcripts under
  `$SBX/home/.claude/projects/`.
- **More terminals** on the same sandbox (grouped sessions, `tmux attach -d`,
  recording raw output) — point another tu session at its tmux dir:
  ```bash
  tu run --name sbx2 --size 160x45 --env TMUX_TMPDIR=$SBX/tmux --env HOME=$SBX/home \
    --env CLAUDE_CONFIG_DIR=$SBX/home/.claude -- env -u TMUX -u TMUX_PANE bash --norc --noprofile
  tu type --name sbx2 "<path-to-built>/forestui --no-self-update $SBX/forest"   # joins as a grouped session
  # or: tu type --name sbx2 "tmux attach -d -t <session>"   (a tmux command typed *inside* tu, on the sandbox server)
  # or: tu type --name sbx2 "script -qfc 'tmux attach -t <session>' $SBX/raw.bin"  (raw bytes the outer terminal gets: titles, OSC 9;4)
  ```
  Detaching the first terminal ends `sandbox.sh` there; with another terminal
  still attached it keeps the sandbox alive and prints the cleanup command.
- **Screenshots** need tu 1.6.0 or newer and no `--font`: tu draws the
  spinner glyphs (`◐◓◑◒`, braille) itself, and PNGs show dim, bold and the
  tags' colours. An older tu draws boxes and full-brightness tags — run
  `tu self update` (from 1.6.0 on, a daemon left over from an older tu is
  restarted by itself when idle).

**Cleanup — this run's sandbox only.** `tu kill` sends SIGKILL, so the
script's own cleanup never runs. Remove the sandbox by the path you recorded:

```bash
tu kill --name sbx; tu kill --name sbx2 2>/dev/null
bash scripts/sandbox.sh --cleanup "$SBX"
```

**Never** loop over `/tmp/fui-sandbox.*`: the user may be testing by hand in
one right now — a glob cleanup once killed theirs mid-review.

## Multi-terminal testing

forestui uses tmux grouped sessions so multiple terminals can share the same
windows but navigate independently. To test this kind of behavior — or any
scenario where two users/terminals interact with the same forestui session —
launch multiple `tu` instances sharing the same `TMUX_TMPDIR`:

```bash
tu run --name fui-a --env TMUX_TMPDIR=$FUI_TEST_DIR \
  --cwd <project-root> -- env -u TMUX $FUI_CMD
tu run --name fui-b --env TMUX_TMPDIR=$FUI_TEST_DIR \
  --cwd <project-root> -- env -u TMUX $FUI_CMD
```

Because they share `TMUX_TMPDIR`, they connect to the same tmux server.
The first creates the original session; subsequent ones join it as grouped
sessions — exactly like a user opening forestui from multiple terminals.

This lets you:
- Act in one session (`tu press --name fui-b t`) and screenshot the other
  (`tu screenshot --name fui-a`) to confirm it wasn't affected
- Verify that window creation from either terminal targets the correct session
- Check that both status bars show consistent info (same session name, same
  window list) despite being different tmux sessions internally
- Test any feature where "what happens in terminal A vs terminal B" matters

You can launch as many parallel sessions as needed (fui-a, fui-b, fui-c, ...).
Clean up ALL of them when done.
