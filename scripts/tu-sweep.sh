#!/usr/bin/env bash
#
# tu-sweep.sh — drive forestui through the UC-53..UC-70 hotkey sweep and capture
# one PNG plus one text frame per case.
#
# The text frames are the comparable artifact: they diff cleanly, so the same
# sweep run against two builds shows exactly which screens differ. The PNGs are
# for human eyeballing (colour, focus highlight) and are not committed.
#
#   usage: scripts/tu-sweep.sh <label> <forestui-command...>
#
#   examples:
#     scripts/tu-sweep.sh rust    ./target/release/forestui
#     scripts/tu-sweep.sh python  /path/to/.venv/bin/forestui
#
# Output:
#   doc/rust-rewrite/baseline/<label>/UC-NN-*.txt   committed, diffable
#   doc/rust-rewrite/screenshots/<label>/UC-NN-*.png gitignored
#
# The sweep builds its own throwaway forest, HOME and tmux server, and stubs
# vim/mc/claude so the window-creating hotkeys produce windows that stay alive
# long enough to be named. It never touches the caller's ~/forest or tmux.
#
# SHELL is pinned rather than inherited, because it decides both what tmux runs
# in every window forestui opens and which startup-file hook a Claude window is
# launched through — and the fixture HOME is empty. On a machine whose shell is
# zsh, each of those windows was taken over by zsh-newuser-install ("you have
# no zsh startup files") and the command never ran. The windows still existed
# and were still named, so every frame assertion passed while the stubs had
# never once been executed.
#
# /bin/sh specifically, because it reads next to no startup files and its
# prompt is a bare `$`: bash would pull in the system-wide /etc/bash.bashrc,
# whose banner differs per distribution and would land in committed frames.

set -uo pipefail

LABEL="${1:?usage: tu-sweep.sh <label> <forestui-command...>}"
shift
FUI_CMD=("$@")
[ "${#FUI_CMD[@]}" -gt 0 ] || { echo "no forestui command given" >&2; exit 2; }

REPO="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
FRAMES="$REPO/doc/rust-rewrite/baseline/$LABEL"
SHOTS="$REPO/doc/rust-rewrite/screenshots/$LABEL"
SESS="sweep-$LABEL"

# tmux refuses long socket paths, so the server dir has to be short.
TMUXDIR="$(mktemp -d /tmp/fuisweepXXXX)"
# A fixed template, not the platform default: the LOCATION box hugs the path,
# so the path's *length* is part of every frame that shows it. macOS's default
# mktemp dir lands under /var/folders/<xx>/<random>/T with a variable-length
# prefix, which is why committed baselines did not reproduce across machines.
ROOT="$(mktemp -d /tmp/fui-sweep.XXXXXX)"

cleanup() {
  # UC-113's stand-in Claude process, if the run stopped before it ended.
  [ -n "${HB_PID:-}" ] && kill "$HB_PID" >/dev/null 2>&1
  tu kill --name "$SESS" >/dev/null 2>&1
  tu kill --name "$SESS-b" >/dev/null 2>&1
  tu kill --name "$SESS-c" >/dev/null 2>&1
  # Killing the tu clients leaves the fixture's tmux server running — and the
  # forestui inside it, ticking away — with its socket about to be deleted.
  # Stop it first, through tu and on this fixture's own TMUX_TMPDIR, so
  # nothing outlives the sweep.
  # The socket is named outright and TMUX/TMUX_PANE are stripped: tmux reads
  # $TMUX before TMUX_TMPDIR, so a tu daemon started from inside tmux would
  # otherwise aim kill-server at the developer's own live server.
  tu run --name "$SESS-kill" -- env -u TMUX -u TMUX_PANE \
    tmux -S "$TMUXDIR/tmux-$(id -u)/default" kill-server >/dev/null 2>&1
  sleep 1
  tu kill --name "$SESS-kill" >/dev/null 2>&1
  rm -rf "$TMUXDIR" "$ROOT"
}
trap cleanup EXIT

rm -rf "$FRAMES" "$SHOTS"
mkdir -p "$FRAMES" "$SHOTS" "$ROOT"/{home/.config/forestui,src,forest,bin}

# ---------------------------------------------------------------- fixture

for stub in vim mc claude; do
  printf '#!/bin/sh\necho "%s stub $*"\nexec sleep 600\n' "$stub" > "$ROOT/bin/$stub"
  chmod +x "$ROOT/bin/$stub"
done

# The Claude stub also records the birth stamp of the window it was started in.
# That stamp is what tells the title-sync hook a window is forestui's, and it is
# invisible in a screenshot — a build that stopped writing it would render an
# identical frame. Read with show-options rather than a #{@...} format: a
# server-scoped value of the same name shadows the window's one in formats.
#
# forestui also runs `claude --help` once at startup, to learn whether this
# Claude knows `--remote-control`. The stub answers it like a current Claude
# and exits: recording it would put the app's own window first in birth.txt,
# and sleeping would hold the probe until its timeout.
cat > "$ROOT/bin/claude" <<STUB
#!/bin/sh
if [ "\$1" = "--help" ]; then
  echo "  --remote-control [name]  Start an interactive session with Remote Control enabled"
  exit 0
fi
echo "claude stub \$*"
printf '%s\t%s\n' \
  "\$(tmux display-message -p '#{window_name}' 2>/dev/null)" \
  "\$(tmux show-options -wqv @claude_birth_name 2>/dev/null)" >> "$ROOT/birth.txt"
# Stays alive as itself — a process named `claude` — rather than exec'ing
# into sleep: forestui's liveness check believes a running claude process,
# not whatever happens to be in the pane's foreground.
while :; do sleep 600; done
STUB
chmod +x "$ROOT/bin/claude"

# A `gh` that answers the four calls both builds make. Without it the GitHub
# section renders "No issues found" on both sides and the issue rows — card,
# title, labels, Create WT button — go uncompared, which is exactly how the
# session cards stayed unexamined for so long.
cat > "$ROOT/bin/gh" <<'GH'
#!/bin/sh
case "$1 $2" in
  "auth status") echo "Logged in to github.com as sweep-user"; exit 0 ;;
  "api user")    echo "sweep-user"; exit 0 ;;
  "repo view")   echo '{"owner":{"login":"sweep-user"},"name":"alpha"}'; exit 0 ;;
  "issue list")
    # Only the --assignee query returns rows; the --author one returns none, so
    # the de-duplication path is exercised too.
    case "$*" in
      *--assignee*)
        cat <<'JSON'
[{"number":326,"title":"Fansly conversation discovery has no backoff","state":"OPEN",
  "url":"https://example.invalid/326","createdAt":"2026-08-01T10:00:00Z",
  "updatedAt":"2026-08-02T10:00:00Z","author":{"login":"sweep-user"},
  "assignees":[{"login":"sweep-user"}],"labels":[{"name":"bug","color":"ff0000"}]},
 {"number":298,"title":"Proactive metrics: coalesced FIRE rows overcount","state":"OPEN",
  "url":"https://example.invalid/298","createdAt":"2026-07-20T10:00:00Z",
  "updatedAt":"2026-07-21T10:00:00Z","author":{"login":"sweep-user"},
  "assignees":[],"labels":[{"name":"metrics","color":"00ff00"},{"name":"p2","color":"0000ff"}]}]
JSON
        ;;
      *) echo "[]" ;;
    esac
    exit 0 ;;
esac
exit 1
GH
chmod +x "$ROOT/bin/gh"

# A terminal window runs a login shell, and on a machine with a message of
# the day a fresh HOME gets it once a day — load, memory, the machine's IP
# address — straight into a committed frame. `.hushlogin` turns it off.
touch "$ROOT/home/.hushlogin"

cat > "$ROOT/home/.gitconfig" <<'EOF'
[user]
  name = Test
  email = test@example.com
[init]
  defaultBranch = main
EOF

for name in alpha beta gamma; do
  d="$ROOT/src/$name"
  mkdir -p "$d"
  git -c init.defaultBranch=main init -q "$d"
  echo "# $name" > "$d/README.md"
  git -C "$d" add -A
  git -C "$d" -c user.name=Test -c user.email=t@e.com commit -qm "init $name"
  git -C "$d" branch -q feat/other
  git -C "$d" branch -q release-2
done
git -C "$ROOT/src/alpha" worktree add -q -b feat/wt-a "$ROOT/forest/alpha/wt-a"
REF="$(git -C "$ROOT/src/alpha" rev-parse --short HEAD)"

# gamma is deliberately NOT in the config, and owns a worktree OUTSIDE the
# forest directory — that is what the add-time reconcile scan (python: the
# "Import existing worktrees" checkbox) has to discover.
git -C "$ROOT/src/gamma" worktree add -q -b feat/imported "$ROOT/outside/gamma-imported"

# Claude sessions, so the RECENT SESSIONS cards actually render. Without these
# both builds only ever show "No sessions found", and that whole section goes
# uncompared.
seed_sessions() {
  local target="$1" count="$2"
  # The app canonicalises before building the folder name, and on macOS that
  # turns /var/... into /private/var/..., so seed against the resolved path.
  local resolved folder
  resolved="$(cd "$target" && pwd -P)"
  # Claude's own folder rule: every non-alphanumeric becomes a dash, not just
  # '/'. The mktemp root has a dot in it, so slash-only seeds a folder the app
  # never reads. This is byte-wise and never truncates, unlike Claude (UTF-16
  # units, hashed past 200): right for an ASCII mktemp root, not in general.
  folder="$(printf '%s' "$resolved" | LC_ALL=C sed 's/[^a-zA-Z0-9]/-/g')"
  local dir="$ROOT/home/.claude/projects/$folder"
  mkdir -p "$dir"
  for i in $(seq 1 "$count"); do
    cat > "$dir/session-$i.jsonl" <<SESSION
{"type":"user","timestamp":"2026-08-0${i}T10:00:00Z","message":{"content":"session $i: refactor the detail pane so the cards line up"}}
{"type":"assistant","timestamp":"2026-08-0${i}T10:00:05Z","message":{"content":[{"type":"text","text":"looking at the card layout now"}]}}
{"type":"user","timestamp":"2026-08-0${i}T10:01:00Z","message":{"content":"and then check it against the python build"}}
SESSION
  done
}
# Repository only. Seeding the worktree too pushes Textual's RENAME inputs off
# a 70-row screen, and the rename flow then clicks on nothing.
seed_sessions "$ROOT/src/alpha" 3

# Workspaces (issue #74, UC-103..114): a plain folder `acme` holding the
# repositories `api` and `web` and a plain folder `notes`, a sibling
# `acme-other` whose Claude folder name merely extends acme's, a second plain
# folder for the name check, and an untracked repository `delta` for the
# add modal's repository detection. Added through the modal in UC-103, so
# every frame before it is unchanged.
WS="$ROOT/work/acme"
mkdir -p "$WS/notes" "$ROOT/work/acme-other" "$ROOT/work/second"
for name in api web; do
  git -c init.defaultBranch=main init -q "$WS/$name"
  echo "# $name" > "$WS/$name/README.md"
  git -C "$WS/$name" add -A
  git -C "$WS/$name" -c user.name=Test -c user.email=t@e.com commit -qm "init $name"
done
git -c init.defaultBranch=main init -q "$ROOT/src/delta"
# A repository inside the second plain folder: added on its own first, then
# absorbed when its folder becomes a workspace (UC-114).
git -c init.defaultBranch=main init -q "$ROOT/work/second/svc"
# One session at the workspace root, one inside `api`, one in the sibling.
# Each records its own cwd, the way Claude does.
# Each at its own hour: equal timestamps would leave the card order to
# whichever transcript the directory listing returns first.
seed_cwd_session() { # dir id text hour
  local resolved folder dir
  resolved="$(cd "$1" && pwd -P)"
  folder="$(printf '%s' "$resolved" | LC_ALL=C sed 's/[^a-zA-Z0-9]/-/g')"
  dir="$ROOT/home/.claude/projects/$folder"
  mkdir -p "$dir"
  cat > "$dir/$2.jsonl" <<SESSION
{"type":"user","cwd":"$resolved","sessionId":"$2","timestamp":"2026-08-05T$4:00:00Z","message":{"content":"$3"}}
{"type":"assistant","cwd":"$resolved","timestamp":"2026-08-05T$4:00:05Z","message":{"content":[{"type":"text","text":"on it"}]}}
SESSION
}
seed_cwd_session "$WS" ws-root "plan the domains migration across repos" 09
seed_cwd_session "$WS/api" ws-api "fix the dns check in the api" 10
seed_cwd_session "$ROOT/work/acme-other" ws-sibling "sibling session must not show" 11

# Written the way an older build left it, retired `default_terminal` and
# `theme` keys included: they must not stop the file loading — the custom
# button below would vanish from every frame if they did.
cat > "$ROOT/home/.config/forestui/settings.json" <<'EOF'
{"default_editor":"vim","default_terminal":"","branch_prefix":"feat/","theme":"system",
 "custom_buttons":[{"label":"Opus","prefix":"opus","command":"claude --model opus"}]}
EOF

cat > "$ROOT/forest/.forestui-config.json" <<EOF
{"repositories":[
 {"id":"11111111-1111-4111-8111-111111111111","name":"alpha","source_path":"$ROOT/src/alpha",
  "worktrees":[{"id":"22222222-2222-4222-8222-222222222222","name":"wt-a","branch":"feat/wt-a",
   "path":"$ROOT/forest/alpha/wt-a","is_archived":false,"sort_order":0,
   "last_modified":"2026-08-14T10:00:00Z","base_branch":"main","created_from_ref":"$REF"}]},
 {"id":"33333333-3333-4333-8333-333333333333","name":"beta","source_path":"$ROOT/src/beta","worktrees":[]}]}
EOF

# ---------------------------------------------------------------- helpers

press() { tu press --name "$SESS" "$@" >/dev/null 2>&1; }
# `--` matters: text starting with a dash is otherwise parsed as a flag,
# which silently types nothing at all.
type_()  { tu type  --name "$SESS" -- "$1" >/dev/null 2>&1; }
focus_app() { press Ctrl+B 0; sleep 0.7; }

# Wait until the screen shows <regex>, rather than sleeping a fixed amount.
# Textual repaints noticeably slower than ratatui, so a fixed sleep captures the
# two builds at different points in the same interaction.
# await <regex> [timeout-ms] — block until the screen shows something.
#
# A timeout is reported rather than swallowed. It used to return quietly and
# the caller captured anyway, so a case that never reached its state still
# wrote a frame — and that frame diffed clean against a baseline captured the
# same way, which is a green test for a screen nobody ever saw.
await() {
  if ! tu wait --name "$SESS" --text "$1" --timeout "${2:-12000}" >/dev/null 2>&1; then
    printf '  WAIT-TIMEOUT  %s\n' "$1" >&2
    WAIT_TIMEOUTS=$((WAIT_TIMEOUTS + 1))
  fi
}
WAIT_TIMEOUTS=0

# capture <UC-ID> <slug> [session] — one PNG plus one normalised text frame.
#
# Volatile cells (relative times, commit hashes, temp paths, the tmux clock and
# the session's own dev-mode timestamp) are masked so two runs of the same build
# diff clean and two builds differ only where behaviour differs.
capture() {
  local id="$1" slug="$2" sess="${3:-$SESS}"
  tu screenshot --name "$sess" --png -o "$SHOTS/$id-$slug.png" >/dev/null 2>&1
  tu screenshot --name "$sess" 2>/dev/null \
    | ROOT="$ROOT" HOST="$(hostname)" HOST_SHORT="$(hostname -s)" WHO="$(id -un)" \
      FUI_BIN="${FUI_CMD[0]}" python3 -c '
import json, os, re, sys
root = os.environ["ROOT"]
text = json.load(sys.stdin)["content"]
text = text.replace(root, "<ROOT>")
# The command line is echoed in frames that show a shell. CLAUDE.md tells you
# to pass an absolute binary path when the tu cwd is not the repo, which would
# otherwise put a local path — and the branch worktree it was built in — into a
# committed frame, making the baseline depend on who ran the sweep and from
# where.
text = text.replace(os.environ["FUI_BIN"], "<forestui>")
# Fresh Claude sessions run under a pre-minted `--session-id <uuid>`, freshly
# random per launch — before the 7-hex rule below eats fragments of it.
text = re.sub(
    r"\b[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}\b",
    "<uuid>",
    text,
)
# A dev instance names its window "forestui-dev-HHMM" — masked before the pid
# rule below, whose pattern would otherwise swallow the timestamp as a pid.
# (This whole program lives in a single-quoted shell string: no apostrophes.)
text = re.sub(r"dev-\d{4}", "dev-<hhmm>", text)
# The Settings dialog animates the chosen agent spinner in place, so which
# frame a capture lands on is chance. Pin it to the first one.
text = re.sub(r"[◐◓◑◒] Half circle", "◐ Half circle", text)
# The same for the spinner of a working agent in the sidebar (UC-113/114).
text = re.sub(r"[◐◓◑◒]", "◐", text)
# Grouped sessions are named "forestui-<forest>-<pid>". Before the sha rule:
# a 7-digit pid is also seven hex characters, and whichever rule ran first
# used to decide whether the frame said <pid> or <sha> — a coin flip per run
# that kept dirtying UC-82.
text = re.sub(r"(forestui-[a-z0-9-]+?)-\d+\b", r"\1-<pid>", text)
text = re.sub(r"\b[0-9a-f]{7}\b", "<sha>", text)
# Bare or parenthesised: session cards and issue rows print "N days ago"
# with no parentheses, and an unmasked one rots the committed frames daily.
text = re.sub(r"\b(\d+|an?) (seconds?|minutes?|hours?|days?|months?|years?) ago\b", "<rel>", text)
text = re.sub(r"\ba moment ago\b", "<rel>", text)
text = re.sub(r"\(now\)", "(<rel>)", text)
text = re.sub(r"\d{2}:\d{2} \d{2}-\w{3}-\d{2}", "<clock>", text)
# tmux prints the machine name in its status bar and the shell prompt inside a
# terminal window prints `user@host`. These frames are committed and travel to a
# public PR, so neither the machine nor the account reaches the baseline. Longest
# first: the short name is a prefix of the FQDN.
text = text.replace(os.environ["HOST"], "<host>")
text = text.replace(os.environ["HOST_SHORT"], "<host>")
text = text.replace(os.environ["WHO"], "<user>")
text = re.sub(r"\"[0-9a-f-]{8,}\"", "\"<host>\"", text)
# The Rust build runs from source at 0.0.0 while the Python build is an
# installed release; masking the version keeps the header comparable.
text = re.sub(r"forestui v\S+", "forestui v<version>", text)
print("\n".join(line.rstrip() for line in text.splitlines()))
' > "$FRAMES/$id-$slug.txt"
  printf '  %s %s\n' "$id" "$slug"
}

# assert <UC-ID> <description> <expected> <actual>
#
# Screens prove what the user sees; these prove what actually happened on disk.
# Both builds write the same file, so the outcomes diff as easily as the frames.
ASSERTIONS="$FRAMES/ASSERTIONS.txt"
: > "$ASSERTIONS"
assert() {
  local id="$1" what="$2" expected="$3" actual="$4" verdict=FAIL
  [ "$expected" = "$actual" ] && verdict=PASS
  printf '%-4s %-9s %-46s expected=%-28s actual=%s\n' \
    "$verdict" "$id" "$what" "$expected" "$actual" >> "$ASSERTIONS"
  [ "$verdict" = PASS ] || printf '    !! %s %s: expected %s, got %s\n' \
    "$id" "$what" "$expected" "$actual" >&2
}

# tmux_q <tmux args...> — a tmux command's output, from the fixture's own
# server. Run through tu like everything else, never from this shell, with
# the socket named outright and TMUX/TMUX_PANE stripped — the same guard the
# cleanup's kill-server uses, for the same reason.
tmux_q() {
  local out="$ROOT/tmux-q.out"
  rm -f "$out" "$out.tmp"
  tu kill --name "$SESS-q" >/dev/null 2>&1
  tu run --name "$SESS-q" -- env -u TMUX -u TMUX_PANE sh -c \
    'sock="$1"; out="$2"; shift 2; tmux -S "$sock" "$@" > "$out.tmp" 2>&1; mv "$out.tmp" "$out"' \
    tmux_q "$TMUXDIR/tmux-$(id -u)/default" "$out" "$@" >/dev/null 2>&1
  for _ in $(seq 1 100); do [ -f "$out" ] && break; sleep 0.05; done
  cat "$out" 2>/dev/null
  tu kill --name "$SESS-q" >/dev/null 2>&1
}

# ---------------------------------------------------------------- run

echo "sweeping $LABEL -> $FRAMES"

# The Python build's ensure_tmux re-execs the bare name `forestui`, so the
# command's own directory has to be on PATH or the tmux session dies instantly.
# The Rust build resolves itself via current_exe() and does not need this.
CMD_DIR="$(cd "$(dirname "${FUI_CMD[0]}")" && pwd)"

tu kill --name "$SESS" >/dev/null 2>&1
tu run --name "$SESS" --size 140x44 \
  --env TMUX_TMPDIR="$TMUXDIR" \
  --env HOME="$ROOT/home" \
  --env CLAUDE_CONFIG_DIR="$ROOT/home/.claude" \
  --env PATH="$CMD_DIR:$ROOT/bin:$(dirname "$(command -v tmux)"):/usr/bin:/bin:/usr/sbin:/sbin" \
  --env FORESTUI_NO_AUTO_UPDATE=1 \
  --env SHELL=/bin/sh \
  --cwd "$REPO" \
  -- env -u TMUX "${FUI_CMD[@]}" "$ROOT/forest" >/dev/null 2>&1
sleep 6

capture UC-53 boot-repository-detail

# UC-95/96: the fixture must actually exercise every section, and the capture
# must be tall enough to show it. A section that falls back to its empty state —
# or scrolls off the frame — is a section nobody is comparing. The session cards
# went unexamined that way for days, and the issue rows right behind them.
tu resize --name "$SESS" 140x140 >/dev/null 2>&1
sleep 2.0
capture UC-96 repository-pane-full-height
tall="$FRAMES/UC-96-repository-pane-full-height.txt"

has_in_tall() { grep -qE "$1" "$tall" 2>/dev/null && echo yes || echo no; }
assert UC-96 sessions-rendered "yes" "$(has_in_tall 'msgs')"
assert UC-96 issues-rendered   "yes" "$(has_in_tall '#326|#298')"
assert UC-96 no-empty-sections "yes" \
  "$(grep -qE 'No sessions found|No issues found|No repositories' "$tall" && echo no || echo yes)"

tu resize --name "$SESS" 140x44 >/dev/null 2>&1
sleep 1.5

# UC-90: mouse reporting must be on, in any-motion mode, on both builds.
#
# This assertion used to demand the opposite of the Rust build — motion
# reporting was treated as a defect there, because every report woke the loop
# and repainted and that read as flicker. But `?1003h` is the only way a
# terminal reports a bare pointer move, so refusing it makes hover impossible
# rather than merely unstyled, and the stylesheet this port follows has 25
# `:hover` rules. The repaint is now gated on the hovered target *changing*, so
# motion is cheap and both builds legitimately want it on.
mouse_mode="$(tu mouse state --name "$SESS" 2>/dev/null | python3 -c "
import json,sys
try:
    s=json.load(sys.stdin)
    print(('on' if s.get('enabled') else 'off') + ':' + str(s.get('mode')))
except Exception:
    print('unknown')")"
capture UC-90 mouse-reporting-mode
assert UC-90 mouse-enabled "on" "${mouse_mode%%:*}"
assert UC-90 any-motion-for-hover "yes" \
  "$([ "${mouse_mode##*:}" = "AnyMotion" ] && echo yes || echo no)"

# The Textual tree needs one extra Down: the first press only highlights the
# root before selection follows the cursor.
press Down; sleep 1.2
if [ "$LABEL" = "python" ]; then press Down; sleep 1.2; fi
capture UC-54 worktree-detail

for spec in "a:UC-55:modal-add-repository:Repository Path|becomes a repository" \
            "w:UC-56:modal-add-worktree:Worktree Name" \
            "s:UC-57:modal-settings:BRANCH PREFIX" \
            "d:UC-58:modal-confirm-delete:Permanently delete"; do
  IFS=: read -r key id slug expect <<< "$spec"
  focus_app; press "$key"
  await "$expect"; sleep 0.8
  capture "$id" "$slug"
  focus_app; press Escape; sleep 1.0
done

# UC-57, Claude tab: Settings is tabbed (issue #67) and opens on General, with
# the tab bar focused — two Rights reach the page that carries the custom-
# button count. The frozen python baseline has no tabs, so rust only.
if [ "$LABEL" != "python" ]; then
  focus_app; press s
  await "BRANCH PREFIX"; sleep 0.8
  press Right; press Right
  await "CUSTOM CLAUDE BUTTONS"; sleep 0.5
  capture UC-57 modal-settings-claude
  assert UC-57 custom-button-count-on-claude-tab "yes" \
    "$(grep -q '1 custom button configured' "$FRAMES/UC-57-modal-settings-claude.txt" && echo yes || echo no)"
  focus_app; press Escape; sleep 1.0
fi

# Every window is named after the worktree alone; what opened it is the tab's
# tag, drawn as `<tag>|<name>` once forestui has formatted the window. Names
# are unique within a kind only, so only the second Claude window (YOLO)
# carries a `:2`. The last field is a regex and keeps its colons.
for spec in "e:UC-60:window-editor:edit[|]alpha:wt-a" \
            "t:UC-61:window-terminal:term[|]alpha:wt-a" \
            "o:UC-62:window-files:files[|]alpha:wt-a" \
            "n:UC-63:window-claude:claude[|]alpha:wt-a" \
            "y:UC-64:window-claude-yolo:yolo[|]alpha:wt-a:2"; do
  IFS=: read -r key id slug pattern <<< "$spec"
  focus_app; press "$key"
  await "$pattern"
  sleep 1.0
  capture "$id" "$slug"
done

# UC-97: a Claude window forestui opens carries a birth stamp equal to its own
# name. The title-sync hook treats an unstamped window as somebody else's and
# leaves it alone, so losing the stamp disables the feature silently while every
# frame stays identical. This also proves the stubs run at all — the assertion
# is written by the stub itself.
birth_line="$(head -1 "$ROOT/birth.txt" 2>/dev/null)"
assert UC-97 claude-stub-ran "yes" "$([ -n "$birth_line" ] && echo yes || echo no)"
assert UC-97 window-stamped-with-its-name "${birth_line%%	*}" "${birth_line##*	}"

# UC-98: the window outlives Claude. Claude is a job of the window's own shell
# rather than the window's command, and that is what keeps Ctrl-C — or Claude's
# own Ctrl-Z suspend, which no stub can imitate — from leaving a pane with
# nothing left in it to type at. Going back to a window whose command *is*
# Claude renders frames identical to these, so the proof has to be a shell
# answering a question after the command in front of it is gone.
#
# SHELL is /bin/sh here, so this drives the POSIX `ENV` hook specifically. The
# zsh and bash hooks are covered by unit tests on the generated files and were
# driven by hand; a sweep can only ever exercise the shell it pins.
#
# The stub UC-64 started is still in the foreground of the window it opened.
press Ctrl+C; sleep 1.0
type_ 'echo alive-$((6*7))'; press Enter
await 'alive-42'
alive="$(tu screenshot --name "$SESS" 2>/dev/null | python3 -c '
import json, sys
print("yes" if "alive-42" in json.load(sys.stdin)["content"] else "no")')"
assert UC-98 shell-outlives-claude "yes" "$alive"

# Editor reuses its window; terminal always opens a new, uniquified one.
focus_app; press e
# Nothing new appears — that is the whole point of the case — so there is no
# screen condition to wait on. `await "edit|alpha"` would look like one but match
# the status bar UC-60 already left behind. The extra settle also carries the
# UC-60 editor toast safely past its 5 s expiry before UC-67 captures.
sleep 2.0
capture UC-65 window-editor-reused
focus_app; press t
await "term[|]alpha:wt-a:2"; sleep 1.0
capture UC-66 window-terminal-uniquified

# --- UC-99 / UC-100: tags, names and editor reuse (rust only) ---------------
#
# What a tab says is drawn by tmux from window options forestui stamps, so the
# frame alone cannot tell a tag from a name prefix. These read the options
# back off the fixture's own server.
if [ "$LABEL" != "python" ]; then
  # The custom button (prefix "opus") opens a third Claude window: same kind,
  # so `:3`. Clicked by its label in the worktree's detail pane.
  focus_app
  tu mouse click --name "$SESS" --on-text "Opus" >/dev/null 2>&1
  await "opus[|]alpha:wt-a:3"; sleep 1.0
  # Eight windows do not fit a 140-column status line; tmux would elide some.
  tu resize --name "$SESS" 220x44 >/dev/null 2>&1; sleep 1.5
  capture UC-99 tags-and-names
  bar="$(tail -1 "$FRAMES/UC-99-tags-and-names.txt")"
  for tab in "1:edit|alpha:wt-a" "2:term|alpha:wt-a" "3:files|alpha:wt-a" \
             "4:claude|alpha:wt-a" "5:yolo|alpha:wt-a:2" "6:term|alpha:wt-a:2" \
             "7:opus|alpha:wt-a:3"; do
    assert UC-99 "tab $tab" "yes" "$(case "$bar" in *"$tab"*) echo yes ;; *) echo no ;; esac)"
  done
  windows="$(tmux_q list-windows -a -F '#{window_index} #{@forestui_kind} #{@forestui_tag} #{window_name}')"
  for line in "1 edit edit alpha:wt-a" "2 term term alpha:wt-a" "3 files files alpha:wt-a" \
              "4 claude claude alpha:wt-a" "5 claude yolo alpha:wt-a:2" \
              "6 term term alpha:wt-a:2" "7 claude opus alpha:wt-a:3"; do
    assert UC-99 "stamped $line" "yes" \
      "$(printf '%s\n' "$windows" | grep -qxF "$line" && echo yes || echo no)"
  done
  assert UC-99 every-window-stamped-with-its-path "7" \
    "$(tmux_q list-windows -a -F '#{@forestui_path}' | grep -cxF "$ROOT/forest/alpha/wt-a")"
  tu resize --name "$SESS" 140x44 >/dev/null 2>&1; sleep 1.0

  # UC-100: the editor is found by its stamps, not its name — renamed by
  # hand, it is still the worktree's editor, and pressing `e` selects it.
  editor="$(tmux_q list-windows -a -F '#{window_id} #{@forestui_kind}' | awk '$2 == "edit" {print $1; exit}')"
  tmux_q rename-window -t "$editor" "my editor" >/dev/null
  focus_app; press e
  await "edit[|]my editor"; sleep 1.5
  capture UC-100 editor-reused-after-rename
  assert UC-100 still-one-editor-window "1" \
    "$(tmux_q list-windows -a -F '#{@forestui_kind}' | grep -cx edit)"
  assert UC-100 renamed-editor-selected "$editor" \
    "$(tmux_q list-windows -F '#{window_active} #{window_id}' | awk '$1 == 1 {print $2}')"
  # Back to its own name, so the frames after this one stay what they were.
  tmux_q rename-window -t "$editor" "alpha:wt-a" >/dev/null
fi

focus_app; press A; sleep 1.2
capture UC-67 archived-section-toggle
focus_app; press h
# The MANAGE section's box is below the fold at 140x44; what archiving visibly
# changes is the sidebar, where the worktree moves into the Archived section.
# The settle also outlives the UC-66 terminal toast, keeping the frame clean.
await 'wt-a \(alpha\)'; sleep 2.5
capture UC-68 worktree-archived
focus_app; press h
await '└─ wt-a'; sleep 0.8
capture UC-69 worktree-unarchived

focus_app; press r; sleep 1.5
capture UC-70 refresh

# ------------------------------------------------- flows (UC-78 .. UC-82)
#
# Multi-step flows. Unlike the single-key sweep these also assert on disk, in
# ASSERTIONS.txt, because the interesting part of a rename or an import is what
# it did to the worktree and the config — not only what the screen said.
#
# The two builds reach the same controls differently: the Rust detail pane is a
# keyboard focus ring, the Textual one is a scrollable pane of mouse-first
# widgets (ratatui here ignores mouse entirely). Each flow therefore branches on
# $LABEL for the *interaction* while asserting the same *outcome*.

cfg() { python3 -c "
import json,sys
d=json.load(open('$ROOT/forest/.forestui-config.json'))
print(eval(sys.argv[1], {'d': d}))" "$1" 2>/dev/null || echo "<unreadable>"; }

# A taller terminal so the RENAME section is on screen in both builds; the
# Textual layout needs roughly 60 rows to reach it without scrolling.
tu resize --name "$SESS" 140x70 >/dev/null 2>&1; sleep 1.5
focus_app

# --- UC-78 / UC-79: rename the worktree, then its branch ---------------------
#
# Walk to the top first. Earlier phases moved the cursor, and a relative Down
# from wherever it happened to be landed on the wrong row — which silently made
# this flow rename nothing at all.
for _ in 1 2 3 4 5; do press Up; sleep 0.2; done
sleep 1.0
press Down; sleep 1.5
await "WORKTREE"
capture UC-78 rename-before

if [ "$LABEL" = "rust" ]; then
  # Click the field rather than counting Tab/Down steps: the focus ring's length
  # depends on custom buttons and sessions, and after an earlier action focus may
  # already be in the detail pane, so a blind Tab toggles the wrong way.
  tu mouse click --name "$SESS" --on-text "Worktree name" >/dev/null 2>&1
  sleep 0.8; press End; type_ "-renamed"; sleep 0.8
else
  # Textual: click into the pre-filled Input, then append. The double border
  # (`│  │`) is what distinguishes the input box from the label of the same name
  # elsewhere on screen, so target that rather than an occurrence count.
  tu mouse click --name "$SESS" --on-regex "│  │  wt-a" >/dev/null 2>&1
  sleep 0.8; press End; type_ "-renamed"; sleep 0.8
fi
capture UC-78 rename-typed
press Enter; sleep 3.5
capture UC-78 rename-after

assert UC-78 wt-name "wt-a-renamed" "$(cfg "d['repositories'][0]['worktrees'][0]['name']")"
assert UC-78 wt-dir-exists "yes" "$([ -d "$ROOT/forest/alpha/wt-a-renamed" ] && echo yes || echo no)"
assert UC-78 old-dir-gone "yes" "$([ -d "$ROOT/forest/alpha/wt-a" ] && echo no || echo yes)"
assert UC-78 git-worktree-ok "yes" \
  "$(git -C "$ROOT/forest/alpha/wt-a-renamed" rev-parse --git-dir >/dev/null 2>&1 && echo yes || echo no)"

focus_app
if [ "$LABEL" = "rust" ]; then
  tu mouse click --name "$SESS" --on-text "Branch name" >/dev/null 2>&1
  sleep 0.8; press End; type_ "-v2"; sleep 0.8
else
  tu mouse click --name "$SESS" --on-regex "│  │  feat/wt-a" >/dev/null 2>&1
  sleep 0.8; press End; type_ "-v2"; sleep 0.8
fi
press Enter; sleep 3.5
capture UC-79 rename-branch-after

assert UC-79 branch-in-config "feat/wt-a-v2" "$(cfg "d['repositories'][0]['worktrees'][0]['branch']")"
assert UC-79 branch-checked-out "feat/wt-a-v2" \
  "$(git -C "$ROOT/forest/alpha/wt-a-renamed" branch --show-current 2>/dev/null || echo '<none>')"

# --- UC-80: adding a repository adopts its existing worktrees ----------------
#
# The rust build has no "Import existing worktrees" checkbox: the reconcile
# scan adopts whatever `git worktree list` reports, at add time and forever
# after. The python build kept the one-shot opt-in checkbox.
focus_app
press a; await "Repository Path|becomes a repository"; sleep 0.8
type_ "$ROOT/src/gamma"; sleep 1.0
if [ "$LABEL" != "rust" ]; then
  tu mouse click --name "$SESS" --on-text "Import existing worktrees" >/dev/null 2>&1
  sleep 0.6
fi
capture UC-80 import-checked
if [ "$LABEL" = "rust" ]; then
  press Enter
else
  tu mouse click --name "$SESS" --on-regex "│ Add Repository │" >/dev/null 2>&1
fi
await "gamma-imported" 15000
sleep 1
capture UC-80 import-after

assert UC-80 gamma-tracked "gamma" "$(cfg "[r['name'] for r in d['repositories']][-1]")"
assert UC-80 imported-worktree "['feat/imported']" \
  "$(cfg "[w['branch'] for w in d['repositories'][-1]['worktrees']]")"

tu resize --name "$SESS" 140x44 >/dev/null 2>&1; sleep 1

# --- UC-81: a second terminal joins as a grouped session ---------------------
#
# Same TMUX_TMPDIR means the same tmux server, so the second instance joins the
# window group instead of starting its own. Both terminals must see the same
# windows while navigating them independently.
SESS2="$SESS-b"
tu kill --name "$SESS2" >/dev/null 2>&1
tu run --name "$SESS2" --size 140x44 \
  --env TMUX_TMPDIR="$TMUXDIR" \
  --env HOME="$ROOT/home" \
  --env CLAUDE_CONFIG_DIR="$ROOT/home/.claude" \
  --env PATH="$CMD_DIR:$ROOT/bin:$(dirname "$(command -v tmux)"):/usr/bin:/bin:/usr/sbin:/sbin" \
  --env FORESTUI_NO_AUTO_UPDATE=1 \
  --env SHELL=/bin/sh \
  --cwd "$REPO" \
  -- env -u TMUX "${FUI_CMD[@]}" "$ROOT/forest" >/dev/null 2>&1
sleep 7
capture UC-81 grouped-terminal-b "$SESS2"
capture UC-81 grouped-terminal-a "$SESS"

winlist() {
  tu screenshot --name "$1" 2>/dev/null | python3 -c "
import json,sys,re
line=json.load(sys.stdin)['content'].splitlines()[-1]
print(len(re.findall(r'\s\d+:', line)))"
}
assert UC-81 both-see-same-window-count "$(winlist "$SESS")" "$(winlist "$SESS2")"

# Terminal B switches window; terminal A must not follow.
a_before="$(tu screenshot --name "$SESS" 2>/dev/null | python3 -c "
import json,sys,re
line=json.load(sys.stdin)['content'].splitlines()[-1]
m=re.search(r'(\d+):\S*\*', line); print(m.group(1) if m else '?')")"
tu press --name "$SESS2" Ctrl+B n >/dev/null 2>&1; sleep 2
a_after="$(tu screenshot --name "$SESS" 2>/dev/null | python3 -c "
import json,sys,re
line=json.load(sys.stdin)['content'].splitlines()[-1]
m=re.search(r'(\d+):\S*\*', line); print(m.group(1) if m else '?')")"
capture UC-81 grouped-b-switched "$SESS2"
capture UC-81 grouped-a-unmoved "$SESS"
assert UC-81 terminal-a-stayed-put "$a_before" "$a_after"

tu kill --name "$SESS2" >/dev/null 2>&1

# --- UC-82: detach, then relaunch and reattach -------------------------------
#
# Launching through a login shell so the shell survives the detach; if forestui
# were the tu process itself, detaching would kill the session outright.
SESS3="$SESS-c"
tu kill --name "$SESS3" >/dev/null 2>&1
tu run --name "$SESS3" --size 140x44 \
  --env TMUX_TMPDIR="$TMUXDIR" \
  --env HOME="$ROOT/home" \
  --env CLAUDE_CONFIG_DIR="$ROOT/home/.claude" \
  --env PATH="$CMD_DIR:$ROOT/bin:$(dirname "$(command -v tmux)"):/usr/bin:/bin:/usr/sbin:/sbin" \
  --env FORESTUI_NO_AUTO_UPDATE=1 \
  --env SHELL=/bin/sh \
  --cwd "$REPO" \
  -- env -u TMUX bash --noprofile --norc >/dev/null 2>&1
sleep 2
tu type --name "$SESS3" "${FUI_CMD[*]} $ROOT/forest" >/dev/null 2>&1
tu press --name "$SESS3" Enter >/dev/null 2>&1
tu wait --name "$SESS3" --text "MAIN REPOSITORY|WORKTREE|No repositories" --timeout 15000 >/dev/null 2>&1
sleep 2
capture UC-82 reattach-first-run "$SESS3"

tu press --name "$SESS3" Ctrl+B d >/dev/null 2>&1; sleep 2
capture UC-82 reattach-detached "$SESS3"

tu type --name "$SESS3" "${FUI_CMD[*]} $ROOT/forest" >/dev/null 2>&1
tu press --name "$SESS3" Enter >/dev/null 2>&1
tu wait --name "$SESS3" --text "MAIN REPOSITORY|WORKTREE|No repositories" --timeout 15000 >/dev/null 2>&1
sleep 2
capture UC-82 reattach-second-run "$SESS3"

# Reattaching must not leave a second forestui window behind.
fui_windows="$(tu screenshot --name "$SESS3" 2>/dev/null | python3 -c "
import json,sys,re
line=json.load(sys.stdin)['content'].splitlines()[-1]
print(len(re.findall(r'forestui(-dev-\d+)?[-*]?\s', line)))")"
assert UC-82 single-forestui-window "1" "$fui_windows"

tu kill --name "$SESS3" >/dev/null 2>&1

# --- UC-83 .. UC-86: mouse ---------------------------------------------------
#
# Textual is mouse-first; ratatui has no built-in notion of a clickable widget,
# so the Rust build records a rectangle per control each frame and resolves
# clicks against that. Both builds are driven the same way here, by clicking on
# label text, which is what a user actually does.

screen_has() {
  tu screenshot --name "$SESS" 2>/dev/null | python3 -c "
import json,re,sys
print('yes' if re.search(sys.argv[1], json.load(sys.stdin)['content']) else 'no')" "$1"
}
click_text() { tu mouse click --name "$SESS" --on-text "$1" >/dev/null 2>&1; }

focus_app
click_text "beta"; sleep 2
capture UC-83 click-sidebar-row
assert UC-83 detail-follows-click "yes" "$(screen_has 'Repository: beta')"

focus_app
click_text "Terminal"; sleep 3
capture UC-84 click-detail-control
assert UC-84 terminal-window-opened "yes" "$(screen_has 'term[|]beta')"

focus_app
press a; await "Repository Path|becomes a repository"; sleep 0.8
click_text "Cancel"; sleep 1.5
capture UC-86 click-modal-cancel
assert UC-86 modal-dismissed-by-click "no" "$(screen_has 'Repository Path|becomes a repository')"

# --- UC-103..UC-114: workspaces (issue #74, rust only) ----------------------
if [ "$LABEL" != "python" ]; then
  # The sidebar alone: the first 34 columns, so a toast or the detail pane
  # can never satisfy a check meant for a row.
  sidebar_has() {
    tu screenshot --name "$SESS" 2>/dev/null | python3 -c "
import json,re,sys
lines=json.load(sys.stdin)['content'].splitlines()
print('yes' if any(re.search(sys.argv[1], l[:34]) for l in lines) else 'no')" "$1"
  }
  # Click the workspace row by its mark, whatever row it sits on.
  click_workspace() {
    local row
    row="$(tu screenshot --name "$SESS" 2>/dev/null | python3 -c "
import json,sys
for i,l in enumerate(json.load(sys.stdin)['content'].splitlines()):
    if '📁' in l[:34]:
        print(i); break")"
    [ -n "$row" ] && tu mouse click --name "$SESS" 4 "$row" >/dev/null 2>&1
  }
  # Click the sidebar row whose text matches a regex, on its name — past
  # any twisty, which would fold the row instead of selecting it.
  click_sidebar_row() {
    local row
    row="$(tu screenshot --name "$SESS" 2>/dev/null | python3 -c "
import json,re,sys
for i,l in enumerate(json.load(sys.stdin)['content'].splitlines()):
    if re.search(sys.argv[1], l[:34]):
        print(i); break" "$1")"
    [ -n "$row" ] && tu mouse click --name "$SESS" 10 "$row" >/dev/null 2>&1
  }
  # The footer row (second-to-last line) as text.
  footer() { tu screenshot --name "$SESS" 2>/dev/null | python3 -c "
import json,sys
print(json.load(sys.stdin)['content'].splitlines()[-2])"; }
  # Poll for a sidebar state for up to $2 ms: yes if it arrived in time.
  sidebar_within() {
    local want="$1" ms="$2" waited=0
    while [ "$waited" -le "$ms" ]; do
      [ "$(sidebar_has "$want")" = yes ] && { echo yes; return; }
      sleep 0.25; waited=$((waited + 250))
    done
    echo no
  }
  sidebar_gone_within() {
    local want="$1" ms="$2" waited=0
    while [ "$waited" -le "$ms" ]; do
      [ "$(sidebar_has "$want")" = no ] && { echo yes; return; }
      sleep 0.25; waited=$((waited + 250))
    done
    echo no
  }
  win() { tmux_q list-windows -a -F '#{window_name}	#{@forestui_kind}	#{@forestui_tag}	#{@forestui_path}	#{pane_current_path}'; }
  win_field() { win | awk -F '\t' -v n="$1" -v f="$2" '$1 == n {print $f; exit}'; }
  WS_REAL="$(cd "$WS" && pwd -P)"
  # Paths in ASSERTIONS.txt are written relative to the fixture root, which
  # is a fresh mktemp name every run — the committed file must not churn.
  ROOT_REAL="$(cd "$ROOT" && pwd -P)"
  rel() { local p; p="$(cat)"; printf '%s' "${p/#$ROOT_REAL/<ROOT>}"; }

  # UC-103: the add modal decides the kind from the path.
  focus_app
  press a; await "becomes a repository"; sleep 0.5
  type_ "$ROOT/src/delta"; await "Adds a Repository: delta"; sleep 0.5
  capture UC-103 add-detects-repository
  assert UC-103 repository-has-no-name-field "no" "$(screen_has 'Workspace Name')"
  press Ctrl+U; type_ "$WS"; await "Adds a Workspace"; sleep 0.5
  capture UC-103 add-detects-workspace
  assert UC-103 workspace-name-field-shown "yes" "$(screen_has 'Workspace Name')"
  assert UC-103 name-prefilled "yes" "$(screen_has '│acme +│')"
  press Enter; await "Workspace: acme"; sleep 1.0
  capture UC-103 workspace-added
  assert UC-103 workspace-in-config "acme" "$(cfg "d['workspaces'][0]['name']")"
  assert UC-103 workspace-selected "yes" "$(screen_has 'Workspace: acme')"
  assert UC-103 no-start-in "no" "$(screen_has 'START IN')"

  # UC-104: duplicates are refused, however the path is spelled, and so is
  # a repository the workspace already holds (issue #74 R4).
  press a; await "becomes a repository"; sleep 0.5
  type_ "$WS"; await "Already tracked as workspace 'acme'"; sleep 0.3
  capture UC-104 refuses-tracked-path
  assert UC-104 refuses-tracked-path "yes" "$(screen_has "Already tracked as workspace 'acme'")"
  press Ctrl+U; type_ "$WS/"; await 'work/acme/ +│'; await "Already tracked as workspace 'acme'"
  assert UC-104 refuses-trailing-slash "yes" "$(screen_has "Already tracked as workspace 'acme'")"
  press Ctrl+U; type_ "$WS/web"; await "Part of workspace 'acme'"; sleep 0.3
  capture UC-104 refuses-workspace-repository
  assert UC-104 refuses-workspace-repository "yes" "$(screen_has "Part of workspace 'acme'")"
  press Ctrl+U; type_ "$ROOT/work/second"; await "Adds a Workspace"; sleep 0.3
  press Tab; press Ctrl+U; type_ "beta"; await "Name already in use"; sleep 0.3
  capture UC-104 refuses-used-name
  assert UC-104 refuses-used-name "yes" "$(screen_has "Name already in use by repository 'beta'")"
  press Escape; await "Workspace: acme"

  # UC-105: the workspace is a tree (R1): its row after the top-level
  # repositories, folding open onto the repositories directly inside it.
  tu resize --name "$SESS" 140x80 >/dev/null 2>&1; await "Remove Workspace"
  await "2 repositories inside"; sleep 0.5
  capture UC-105 workspace-pane
  assert UC-105 row-after-repositories "yes" "$(tu screenshot --name "$SESS" 2>/dev/null | python3 -c "
import json,sys
lines=[l[:34] for l in json.load(sys.stdin)['content'].splitlines()]
ws=[i for i,l in enumerate(lines) if '📁' in l]
repos=[i for i,l in enumerate(lines) if any(n in l for n in ('alpha','beta','gamma'))]
print('yes' if ws and repos and ws[0] > max(repos) else 'no')")"
  assert UC-105 tree-children "yes" "$(tu screenshot --name "$SESS" 2>/dev/null | python3 -c "
import json,sys
lines=[l[:34].rstrip() for l in json.load(sys.stdin)['content'].splitlines()]
ws=[i for i,l in enumerate(lines) if '📁' in l][0]
print('yes' if lines[ws+1].strip()=='api' and lines[ws+2].strip()=='web' and lines[ws+1].startswith('    ') else 'no')")"
  assert UC-105 no-plain-folder-node "no" "$(sidebar_has 'notes')"
  assert UC-105 sections-in-order "yes" "$(tu screenshot --name "$SESS" 2>/dev/null | python3 -c "
import json,sys
t=json.load(sys.stdin)['content']
want=['WORKSPACE','LOCATION','OPEN IN','CLAUDE: NEW SESSION','CLAUDE: RECENT SESSIONS','MANAGE']
at=[t.find(w) for w in want]
print('yes' if all(a >= 0 for a in at) and at == sorted(at) and 'START IN' not in t else 'no')")"
  assert UC-105 no-git-sections "no" "$(screen_has 'Git Pull|GITHUB ISSUES|Branch:')"
  assert UC-105 remove-control "yes" "$(screen_has 'Remove Workspace')"
  assert UC-105 count "yes" "$(screen_has '2 repositories inside')"
  # The workspace's twisty folds its repositories away and back.
  ws_row="$(tu screenshot --name "$SESS" 2>/dev/null | python3 -c "
import json,sys
for i,l in enumerate(json.load(sys.stdin)['content'].splitlines()):
    if '📁' in l[:34]:
        print(i); break")"
  tu mouse click --name "$SESS" 0 "$ws_row" >/dev/null 2>&1
  assert UC-105 folds-shut "yes" "$(sidebar_gone_within '^  [▼▶ ] api' 2000)"
  capture UC-105 workspace-folded
  tu mouse click --name "$SESS" 0 "$ws_row" >/dev/null 2>&1
  assert UC-105 folds-open "yes" "$(sidebar_within '^  [▼▶ ] api' 2000)"

  # UC-106: the footer shows the keys that apply to what is selected — a
  # repository inside a workspace has no `d` of its own (R13.3).
  ws_footer="$(footer)"
  click_text "beta"; await "Repository: beta"; repo_footer="$(footer)"
  click_text "wt-a"; await "Worktree: +wt-a"; wt_footer="$(footer)"
  capture UC-106 footer-worktree
  click_sidebar_row '^  [▼▶ ] api'; await "Workspace: +acme"; inner_footer="$(footer)"
  capture UC-106 footer-workspace-repository
  click_workspace; await "Workspace: acme"
  capture UC-106 footer-workspace
  has() { printf '%s' "$1" | grep -qE -- "$2" && echo yes || echo no; }
  assert UC-106 workspace-no-add-worktree "no" "$(has "$ws_footer" 'Add Worktree')"
  assert UC-106 workspace-no-archive "no" "$(has "$ws_footer" 'Archive ')"
  assert UC-106 workspace-has-claude "yes" "$(has "$ws_footer" 'n Claude')"
  assert UC-106 workspace-remove "yes" "$(has "$ws_footer" 'd Remove')"
  assert UC-106 repository-add-worktree "yes" "$(has "$repo_footer" 'Add Worktree')"
  assert UC-106 repository-no-archive "no" "$(has "$repo_footer" 'Archive ')"
  assert UC-106 worktree-every-key "yes" "$(has "$wt_footer" 'h Archive')"
  assert UC-106 inner-repository-add-worktree "yes" "$(has "$inner_footer" 'Add Worktree')"
  assert UC-106 inner-repository-no-remove "no" "$(has "$inner_footer" 'd Remove')"
  assert UC-106 add-label "yes" "$(has "$ws_footer" 'a Add ')"

  # UC-107: a repository inside a workspace is a full repository (R5):
  # Add Worktree puts the worktree under <forest>/acme/api (R8).
  click_sidebar_row '^  [▼▶ ] api'; await "Workspace: +acme"; sleep 0.5
  press w; await "Add Worktree"; sleep 1.0
  type_ "feat"; await "acme/api/feat"; sleep 0.3
  capture UC-107 add-worktree-preview
  press Enter; await "Worktree: +feat" 15000; sleep 1.0
  capture UC-107 worktree-created
  assert UC-107 folder "yes" "$([ -d "$ROOT/forest/acme/api/feat" ] && echo yes || echo no)"
  assert UC-107 row-under-api "yes" "$(sidebar_has '^  └─ feat')"
  FEAT_REAL="$(cd "$ROOT/forest/acme/api/feat" && pwd -P)"

  # UC-108: every node launches in its own folder, named after it (R6, R8).
  click_workspace; await "Workspace: acme"; sleep 0.5
  press n; await "claude[|]acme" 8000; sleep 1.0
  assert UC-108 root-name-kind "claude" "$(win_field acme 2)"
  assert UC-108 root-tag "claude" "$(win_field acme 3)"
  assert UC-108 root-path "$(printf %s "$WS_REAL" | rel)" "$(win_field acme 4 | rel)"
  assert UC-108 root-cwd "$(printf %s "$WS_REAL" | rel)" "$(win_field acme 5 | rel)"
  focus_app
  click_sidebar_row '^  [▼▶ ] api'; await "Workspace: +acme"; sleep 0.5
  press n; await "claude[|]acme:api" 8000; sleep 1.0
  assert UC-108 repository-path "$(printf %s "$WS_REAL/api" | rel)" "$(win_field acme:api 4 | rel)"
  assert UC-108 repository-cwd "$(printf %s "$WS_REAL/api" | rel)" "$(win_field acme:api 5 | rel)"
  focus_app
  press t; await "term[|]acme:api" 8000; sleep 1.0
  assert UC-108 terminal-kind "term" "$(win | awk -F '\t' '$1 == "acme:api" && $2 == "term" {print $2; exit}')"
  assert UC-108 terminal-cwd "<ROOT>/work/acme/api" "$(win | awk -F '\t' '$1 == "acme:api" && $2 == "term" {print $5; exit}' | rel)"
  focus_app
  click_sidebar_row '^  └─ feat'; await "Worktree: +feat"; sleep 0.5
  press n; await "claude[|]acme:api:feat" 8000; sleep 1.0
  capture UC-108 launches
  assert UC-108 worktree-name-kind "claude" "$(win_field acme:api:feat 2)"
  assert UC-108 worktree-cwd "$(printf %s "$FEAT_REAL" | rel)" "$(win_field acme:api:feat 5 | rel)"
  focus_app

  # UC-109: the workspace lists its whole tree (R7) — the root, a plain
  # folder, a repository and that repository's worktree, each saying where
  # it ran; the repository lists only its own; each resumes where it began.
  # The worktree's session appears while the workspace is on screen: its
  # project folder joins the watch.
  click_workspace; await "Workspace: acme"; sleep 0.5
  seed_cwd_session "$ROOT/forest/acme/api/feat" ws-feat "polish the feat branch" 12
  seed_cwd_session "$WS/notes" ws-notes "tidy the meeting notes" 08
  await "polish the feat branch" 5000; await "tidy the meeting notes" 5000; sleep 0.5
  capture UC-109 sessions-whole-tree
  assert UC-109 root-session-listed "yes" "$(screen_has 'plan the domains migration')"
  assert UC-109 repository-session-labelled "yes" "$(screen_has 'fix the dns check in the api +in api/')"
  assert UC-109 notes-session-labelled "yes" "$(screen_has 'tidy the meeting notes +in notes/')"
  assert UC-109 worktree-session-labelled "yes" "$(screen_has 'polish the feat branch +in api:feat')"
  assert UC-109 sibling-not-listed "no" "$(screen_has 'sibling session must not show')"
  resume_card() { # text window
    local pos
    pos="$(tu screenshot --name "$SESS" 2>/dev/null | python3 -c "
import json,sys
lines=json.load(sys.stdin)['content'].splitlines()
for i,l in enumerate(lines):
    if sys.argv[1] in l:
        for j in (i, i+1, i+2):
            c=lines[j].rfind('Claude')
            if c > 40:
                print(c+2, j); sys.exit()" "$1")"
    if [ -n "$pos" ]; then tu mouse click --name "$SESS" $pos >/dev/null 2>&1; fi
    await "claude[|]$2" 8000; sleep 1.0
  }
  resume_card 'fix the dns check in the api' 'acme:api:2'
  assert UC-109 resume-repository-cwd "<ROOT>/work/acme/api" "$(win_field acme:api:2 5 | rel)"
  focus_app
  resume_card 'polish the feat branch' 'acme:api:feat:2'
  assert UC-109 resume-worktree-cwd "$(printf %s "$FEAT_REAL" | rel)" "$(win_field acme:api:feat:2 5 | rel)"
  focus_app
  click_sidebar_row '^  [▼▶ ] api'; await "Workspace: +acme"; sleep 1.0
  await "fix the dns check in the api" 5000
  capture UC-109 repository-own-sessions
  assert UC-109 repository-lists-its-own "yes" "$(screen_has 'fix the dns check in the api')"
  assert UC-109 repository-not-root "no" "$(screen_has 'plan the domains migration')"
  assert UC-109 repository-not-worktree "no" "$(screen_has 'polish the feat branch')"
  click_workspace; await "Workspace: acme"; sleep 0.5

  # UC-110: a workspace folder that vanishes hides its row with no keypress,
  # and comes back with its name when the folder does; a repository inside
  # that goes away leaves the tree and returns with its worktree names (R10).
  # The resume toasts must have expired, or the frames depend on timing.
  sidebar_gone_within_screen() {
    local want="$1" ms="$2" waited=0
    while [ "$waited" -le "$ms" ]; do
      [ "$(screen_has "$want")" = no ] && return
      sleep 0.25; waited=$((waited + 250))
    done
  }
  sidebar_gone_within_screen 'Resuming Claude' 8000
  mv "$WS" "$WS.bak"
  assert UC-110 hidden-without-keypress "yes" "$(sidebar_gone_within '📁' 3000)"
  capture UC-110 folder-vanished
  mv "$WS.bak" "$WS"
  assert UC-110 back-without-keypress "yes" "$(sidebar_within '📁 *acme' 3000)"
  assert UC-110 entry-kept "acme" "$(cfg "d['workspaces'][0]['name']")"
  # Moved out of the workspace: renamed inside it, it would still be a
  # repository directly inside — a new one, adopted as such (R2).
  mv "$WS/api" "$ROOT/work/api.away"
  assert UC-110 repository-leaves-the-tree "yes" "$(sidebar_gone_within '^  [▼▶ ] api' 3000)"
  assert UC-110 repository-entry-kept "1" "$(cfg "len([r for r in d['repositories'] if r['name']=='api'])")"
  capture UC-110 repository-vanished
  mv "$ROOT/work/api.away" "$WS/api"
  assert UC-110 repository-returns "yes" "$(sidebar_within '^  [▼▶ ] api' 3000)"
  assert UC-110 worktree-name-kept "yes" "$(sidebar_within '^  └─ feat' 3000)"
  click_workspace; await "Workspace: acme"; sleep 0.5

  # UC-111: a repository appearing inside gets its node, with no keypress.
  git -c init.defaultBranch=main init -q "$WS/infra"
  assert UC-111 child-node-appears "yes" "$(sidebar_within '^  [▼▶ ] infra' 3000)"
  await "3 repositories inside" 3000
  assert UC-111 child-added "yes" "$(screen_has '3 repositories inside')"
  capture UC-111 child-added
  rm -rf "$WS/infra"
  await "2 repositories inside" 3000
  assert UC-111 child-removed "yes" "$(screen_has '2 repositories inside')"
  assert UC-111 child-node-leaves "yes" "$(sidebar_gone_within '^  [▼▶ ] infra' 3000)"

  # UC-112: a worktree made or removed outside forestui shows within 3s —
  # the 30s sweep is gone; git's admin folder is watched instead.
  git -C "$ROOT/src/beta" worktree add -q "$ROOT/forest/beta/ext" -b feat/ext 2>/dev/null
  assert UC-112 external-add-within-3s "yes" "$(sidebar_within '─ ext' 3000)"
  capture UC-112 external-worktree
  git -C "$ROOT/src/beta" worktree remove "$ROOT/forest/beta/ext" 2>/dev/null
  assert UC-112 external-remove-within-3s "yes" "$(sidebar_gone_within '─ ext' 3000)"

  # UC-113: heartbeats still drive agent status with the per-tick stat
  # gone; a session in a repository inside the workspace shows on that
  # repository's row and on the workspace's (R7). A process whose name
  # starts with "claude" stands in for one.
  mkdir -p "$ROOT/bin-hb"; ln -sf "$(command -v sleep)" "$ROOT/bin-hb/claude-hb"
  "$ROOT/bin-hb/claude-hb" 600 & HB_PID=$!
  live="$ROOT/home/.config/forestui/live"; mkdir -p "$live"
  beat() {
    printf '{"session_id":"hb-1","pid":%s,"tmux_pane":"","cwd":"%s","status":"%s","seq":%s}' \
      "$HB_PID" "$WS_REAL/api" "$1" "$2" > "$live/hb-1.json.tmp"
    mv "$live/hb-1.json.tmp" "$live/hb-1.json"
  }
  beat working 1
  assert UC-113 working-icon-on-workspace "yes" "$(sidebar_within '📁 +[^ ] acme' 3000)"
  assert UC-113 working-icon-on-repository "yes" "$(sidebar_within '^  [▼▶ ] [^ ] api' 3000)"
  capture UC-113 status-on-both-rows
  beat idle 2
  assert UC-113 icon-follows-the-report "yes" "$(sidebar_within '📁 *acme' 3000)"
  kill "$HB_PID" 2>/dev/null; HB_PID=""
  rm -f "$live/hb-1.json"
  tu resize --name "$SESS" 140x44 >/dev/null 2>&1; await "MAIN REPOSITORY|WORKSPACE|WORKTREE"

  # UC-114: adding a workspace absorbs a top-level repository inside it —
  # the same entry, no duplicate (R3) — and removing a workspace untracks
  # every repository inside, leaving the folders.
  focus_app
  press a; await "becomes a repository"; sleep 0.5
  type_ "$ROOT/work/second/svc"; await "Adds a Repository: svc"; press Enter
  # Not `await "Repository: svc"`: the dialog's own line says that too.
  assert UC-114 top-level-first "yes" "$(sidebar_within '^  svc' 3000)"
  press a; await "becomes a repository"; sleep 0.5
  type_ "$ROOT/work/second"; await "Adds a Workspace"; press Enter; await "Workspace: second"
  assert UC-114 absorbed "yes" "$(sidebar_within '^  [▼▶ ] svc' 3000)"
  assert UC-114 one-entry "1" "$(cfg "len([r for r in d['repositories'] if r['name']=='svc'])")"
  capture UC-114 absorbed
  press d; await "Remove Workspace"; sleep 0.6; press y
  assert UC-114 second-removed "yes" "$(sidebar_gone_within '📁 *second' 3000)"
  assert UC-114 svc-untracked "0" "$(cfg "len([r for r in d['repositories'] if r['name']=='svc'])")"
  assert UC-114 svc-folder-kept "yes" "$([ -d "$ROOT/work/second/svc/.git" ] && echo yes || echo no)"

  # Leave the fixture as UC-101/102 have always found it: the workspace and
  # its repositories untracked again (through the UI — `d` on a workspace
  # asks to remove it, never to delete files), their windows closed, and
  # the beta terminal the last window used.
  click_workspace; await "Workspace: acme"; sleep 0.5
  press d; await "Remove Workspace"; sleep 0.6
  capture UC-105 remove-workspace-confirm
  assert UC-105 remove-says-folder-kept "yes" "$(screen_has 'The folder is not touched')"
  press y
  assert UC-105 row-removed "yes" "$(sidebar_gone_within '📁' 3000)"
  assert UC-105 removed-from-config "0" "$(cfg "len(d.get('workspaces', []))")"
  assert UC-105 repositories-untracked "0" "$(cfg "len([r for r in d['repositories'] if r['name'] in ('api','web')])")"
  assert UC-105 folder-kept "yes" "$([ -d "$WS/api" ] && echo yes || echo no)"
  git -C "$WS/api" worktree remove --force "$ROOT/forest/acme/api/feat" 2>/dev/null
  for id in $(tmux_q list-windows -a -F '#{window_id}	#{window_name}' | awk -F '\t' '$2 ~ /^acme/ {print $1}'); do
    tmux_q kill-window -t "$id" >/dev/null
  done
  beta_term="$(tmux_q list-windows -a -F '#{window_id}	#{window_name}	#{@forestui_kind}' \
    | awk -F '\t' '$2 == "beta" && $3 == "term" {print $1; exit}')"
  [ -n "$beta_term" ] && tmux_q select-window -t "$beta_term" >/dev/null
  focus_app
  click_text "beta"; await "Repository: beta"; sleep 1.0
fi

# --- UC-101 / UC-102: the tab look, applied and kept (rust only) -----------
if [ "$LABEL" != "python" ]; then
  # Tagged windows, and how many of their inactive "before" values hold $1.
  tagged() { tmux_q list-windows -a -F '#{@forestui_tag}' | grep -c .; }
  befores_with() {
    tmux_q list-windows -a -F '#{@forestui_tag}	#{@forestui_before}' \
      | awk -F '\t' -v c="$1" '$1 != "" && index($2, c) {n++} END {print n + 0}'
  }
  setting() {
    python3 -c "import json,sys; print(json.load(open('$ROOT/home/.config/forestui/settings.json')).get(sys.argv[1]))" "$1" 2>/dev/null
  }
  # Settings → Appearance, onto the separator: Enter lands on the page's
  # first control (theme), five more steps reach the separator.
  open_separator() {
    focus_app; press s; await "BRANCH PREFIX"; sleep 0.5
    press Right; await "TAB PREVIEW"; sleep 0.3
    press Enter Down Down Down Down Down Enter
    await "Tab Separator"; sleep 0.5
  }

  # UC-101: Save applies the look to every tab at once — nothing reopens.
  # Heavy bar (two rows below the current pipe), then the icon to the end.
  open_separator
  press Down Down Enter; sleep 0.5
  press Up Right; sleep 0.3
  press Down Down Down Enter
  await "┃"; sleep 1.0
  capture UC-101 settings-applied
  windows="$(tagged)"
  assert UC-101 every-tab-took-the-separator "$windows" "$(befores_with ┃)"
  assert UC-101 saved-separator "┃" "$(setting tab_separator)"
  assert UC-101 saved-position "end" "$(setting tab_icon_position)"
  assert UC-101 status-line-shows-it "yes" "$(screen_has 'alpha:wt-a.*┃|┃.*alpha:wt-a')"

  # Cancel changes nothing: pick another separator, then cancel the dialog.
  open_separator
  press Down Enter; sleep 0.5
  press Escape; sleep 1.0
  assert UC-101 cancel-left-every-tab "$windows" "$(befores_with ┃)"
  assert UC-101 cancel-left-the-file "┃" "$(setting tab_separator)"

  # UC-102: quitting forestui leaves the tags, separators and formats on
  # the tabs; a new forestui adopts them — a look change reaches them all.
  focus_app; press q; sleep 3
  capture UC-102 quit-tags-stay
  assert UC-102 tabs-keep-their-look "$windows" "$(befores_with ┃)"
  assert UC-102 formats-kept "$windows" \
    "$(tmux_q list-windows -a -F '#{@forestui_managed}#{window-status-format}' | grep -c '^1.*@forestui_before')"
  assert UC-102 status-line-keeps-tags "yes" "$(screen_has 'claude┃alpha:wt-a +[0-9]+:yolo┃')"

  session="$(tmux_q list-sessions -F '#{session_name}' | head -1)"
  # Window 0 is free again: forestui's own window closed with it.
  tmux_q new-window -t "$session:0" "$CMD_DIR/$(basename "${FUI_CMD[0]}") $ROOT/forest" >/dev/null
  await "MAIN REPOSITORY|WORKTREE" 15000; sleep 2
  open_separator
  press Up Enter; sleep 0.5       # heavy bar -> thin bar
  press Down Down Enter           # past the colour to Save
  await "│alpha:wt-a"; sleep 1.0
  capture UC-102 adopted-after-restart
  assert UC-102 restart-adopts-every-tab "$windows" "$(befores_with │)"

  # UC-115: the divider between the sidebar and the detail pane (issue #74
  # R12): dragged, saved on release, kept across a restart, held at its
  # limits, put back by a double-click. Last, so no earlier frame moves.
  divider_col() {
    tu screenshot --name "$SESS" 2>/dev/null | python3 -c "
import json,sys
print(json.load(sys.stdin)['content'].splitlines()[20].find('│'))"
  }
  focus_app
  assert UC-115 default-width "34" "$(divider_col)"
  tu mouse drag --name "$SESS" 34 20 49 20 >/dev/null 2>&1; sleep 0.8
  capture UC-115 dragged
  assert UC-115 follows-the-drag "49" "$(divider_col)"
  assert UC-115 saved-on-release "50" "$(setting sidebar_width)"
  focus_app; press q; sleep 3
  tmux_q new-window -t "$session:0" "$CMD_DIR/$(basename "${FUI_CMD[0]}") $ROOT/forest" >/dev/null
  await "MAIN REPOSITORY|WORKTREE" 15000; sleep 2
  assert UC-115 kept-across-restart "49" "$(divider_col)"
  tu mouse drag --name "$SESS" 49 20 2 20 >/dev/null 2>&1; sleep 0.8
  assert UC-115 held-at-the-minimum "19" "$(divider_col)"
  tu mouse drag --name "$SESS" 19 20 139 20 >/dev/null 2>&1; sleep 0.8
  assert UC-115 held-at-half-the-body "69" "$(divider_col)"
  tu mouse click --name "$SESS" 69 20 --clicks 2 >/dev/null 2>&1; sleep 0.8
  capture UC-115 double-click-reset
  assert UC-115 double-click-resets "34" "$(divider_col)"
  assert UC-115 reset-saved "35" "$(setting sidebar_width)"
fi

echo "done: $LABEL"
if [ "$WAIT_TIMEOUTS" -gt 0 ]; then
  # Loud on purpose: every timed-out wait captured a frame of whatever was on
  # screen instead, so the frames below are not all what they claim to be.
  echo "WARNING: $WAIT_TIMEOUTS wait(s) timed out — those captures are suspect"
fi
echo "assertions:"
sed 's/^/  /' "$ASSERTIONS"
