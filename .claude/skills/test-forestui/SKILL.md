---
name: test-forestui
description: Use tu to visually drive and test forestui in headless terminals — with stubbed tools, or with REAL Claude sessions through scripts/sandbox.sh. Invoke PROACTIVELY when fixing behavioral/visual bugs or developing new features — don't wait to be asked. Lint and typecheck can't catch UI regressions, wrong window names, or broken interactions. ALSO load this before running ANY tmux command for ANY reason — including work that is not testing at all: exploring how a tmux option, hook or format behaves, reproducing something from the tmux docs, checking what a command does, or a one-off spike. The isolation recipe lives here, and a bare tmux command reaches the user's own live forestui session.
allowed-tools: Bash, Read
argument-hint: "[what to test or verify]"
---

# Self-drive forestui with `tu`

Run forestui in a headless terminal, press keys, look at the screen. Use it
whenever a change can be seen or felt. There is no fixed list of tests: decide
what your change could break, and try that.

Run `tu usage` first. It is the reference for every `tu` command and key name.

## Rules

- **Never run `tmux` from Bash**, not even with `TMUX_TMPDIR` or `-L`. You are
  probably inside the developer's live forestui. A tmux command goes into a shell
  that `tu` runs on an isolated server (`fixture.sh shell`, below).
- **Never use the real `~/forest`, `~/.config/forestui` or `~/.claude`.** A
  private tmux is not enough: forestui also reads and writes those. The two setups
  below give it a home of its own.
- **One thing drives `tu` at a time**, subagents and `scripts/tu-sweep.sh` included.
- **Clean up what you started, by its exact path.** Never a glob such as
  `/tmp/fui-*`: the developer may be testing in one.

## Which setup

| The change is about | Use |
|---|---|
| Layout, keys, windows, settings, git | the fixture: seconds to start, `claude` is a stub |
| What a real Claude does: hooks, dialogs, the spinner, transcripts, `/rename` | the sandbox |

## The fixture

```bash
cargo build                                    # forestui re-executes itself: `cargo run` does not work
F=.claude/skills/test-forestui/fixture.sh
D=$($F new); echo "$D"                         # note both: Bash keeps no variables between calls
N=$($F up "$D"); echo "$N"                     # forestui, in a tu session such as `fui-x3Kd9a`
```

It has its own home, Claude config, tmux server and forest, and a repository to add
at `$D/src/demo`. `claude`, `vim` and `mc` are stubs that stay open, and `gh`
fails. `$D/claude.log` lists how each Claude was started. Edit the stubs in
`$D/bin` when a test needs more.

- **Other builds or sizes:** `FUI_BIN=<path>` and `FUI_SIZE=160x50` in front of `up`.
- **A second terminal on the same forest:** `$F up "$D" fui-b`. It joins as a
  grouped session: same windows, its own current one.
- **A second forestui, sharing the settings:** `$F up "$D" fui-b other-forest`.
- **tmux commands, detach and reattach:** `$F shell "$D"` is a shell in the tu
  session it prints. Type them there.
- **Settings and state on disk:** `$D/home/.config/forestui/settings.json` and
  `$D/forest/.forestui-config.json`.

There is no `~/.tmux.conf` in it, so tmux has its defaults: prefix `Ctrl+B`,
windows from 0. Copy the developer's into `$D/home` before `up` if the test needs it.

```bash
$F down "$D"                                   # stops it all and deletes it
```

`tu kill` alone leaves the tmux server and forestui running.

## Driving it

```bash
tu press --name $N a                           # keys: `tu usage` has the names
tu type --name $N "some text"
tu mouse click --name $N --on-text "Terminal"
tu wait --name $N --text "MAIN REPOSITORY" --timeout 10000
tu screenshot --name $N | jq -r .content      # as text
tu screenshot --name $N --png -o <scratchpad>/shot.png    # then Read it
```

- **Text to find things, PNG to judge them.** Color, focus, the selected row and
  the active tab are only in the PNG. Look at one before you call a visible change
  good.
- **Wait for the screen, not the clock:** `tu wait --text`, or `--stable <ms>`.
- **Something looks wrong?** Take a screenshot before trying again.

The footer lists the keys for what is selected, and `src/app/keys.rs` has them all.
`Tab` moves between the sidebar and the page, `Up`/`Down` within them, `Enter`
activates. In dialogs `Tab` moves, `Esc` cancels, and confirmations take `y`/`n`.
`q` quits.

Opening a window (`t`, `n`, …) switches to it. Go back with the prefix and the
number of forestui's own window.

A rename prompt may already hold the current name (`command-prompt -I "#W"`):
`Ctrl+U` clears it.

## Real Claude: the sandbox

`scripts/sandbox.sh` is what the developer runs by hand. It has its own tmux
server, home and Claude config, a demo repository and workspace, and a copy of
the developer's `~/.tmux.conf`. Its comments list the options.

**The login.** With `~/.config/forestui-dev/sandbox-oauth-token` it runs on the
subscription and cannot disturb the real login. Never print that token. Without it
the real credentials are copied, and a refresh in the sandbox may sign the
developer out: ask before running real Claude turns that way.

**Start it** without this session's own `CLAUDE_*` variables, or the sandbox's
Claude takes this conversation for its own:

```bash
cd <worktree>
tu run --name sbx --size 160x45 --cwd "$PWD" -- env -u TMUX -u TMUX_PANE bash -c \
  'for v in $(env | grep -o "^\(CLAUDE[A-Z_]*\|AI_AGENT\)="); do unset ${v%=}; done;
   exec bash scripts/sandbox.sh'          # or: scripts/sandbox.sh --repo <path>
tu wait --name sbx --text "MAIN REPOSITORY|failed at line" --timeout 240000
SBX=$(tu scrollback --name sbx | grep -o "/tmp/fui-sandbox\.[A-Za-z0-9]*" | head -1); echo "$SBX"
```

**In it:**

- **Claude is ready** when its status line shows (`shift\+tab to cycle`), about a
  second after `n` or `y`. Typed earlier, the text stays in the box and `Enter` does
  nothing.
- **The prefix and window numbers are the developer's**, from their
  `~/.tmux.conf`. Read it.
- **Vim mode** may be on, from their Claude config. The first `Esc` then only
  leaves insert mode: stopping a turn takes a second one, and typing afterwards
  needs `i` first.
- **Permission dialogs** need manual mode (`Shift+Tab` cycles) and something Claude
  has to ask about, such as `mkdir -p /tmp/x`.
- **A background task** is only sure to be one if the prompt says so ("in the
  background, then end your turn").
- Keep turns cheap: short answers, `sleep` for a turn that has to last.

**On disk,** to read and never to edit: what the hooks reported in
`$SBX/home/.config/forestui/live/*.json`, Claude's own record in
`$SBX/home/.claude/sessions/*.json`, transcripts in `$SBX/home/.claude/projects/`.

**More terminals:**

- A second forestui on another forest: run `$SBX/second` in another tu session.
- The same sandbox once more (grouped sessions, `tmux attach -d`, raw output):

  ```bash
  tu run --name sbx2 --size 160x45 --env TMUX_TMPDIR=$SBX/tmux --env HOME=$SBX/home \
    --env CLAUDE_CONFIG_DIR=$SBX/home/.claude -- env -u TMUX -u TMUX_PANE bash --norc --noprofile
  tu type --name sbx2 "tmux attach -t <session>"      # typed inside tu, on the sandbox's server
  tu type --name sbx2 "script -qfc 'tmux attach -t <session>' $SBX/raw.bin"   # titles, OSC 9;4
  ```

**Clean up** by the path you noted. `tu kill` does not let the script clean up
after itself:

```bash
tu kill --name sbx; tu kill --name sbx2 2>/dev/null
bash scripts/sandbox.sh --cleanup "$SBX"
```

## Reporting

- **A bug fix:** run the same steps on the build from before it. A test that cannot
  fail there proves nothing.
- **A race:** sweep the timing over many tries, and say how often it happened.
- Say what you saw and what you only assume.
