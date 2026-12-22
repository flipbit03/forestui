#!/usr/bin/env bash
# readme-screenshot.sh — regenerate doc/screenshot_small.png, the README image.
#
#   usage: scripts/readme-screenshot.sh [output.png]
#
# Builds this checkout, then stages a fixed scene and photographs it with tu:
# a few repositories and worktrees, a workspace, earlier sessions on the cards, and Claude
# windows in every agent state — working, waiting on a permission, asking a
# question, finished while you were elsewhere, failed while you were
# elsewhere — so the tabs, the sidebar and the session cards all show their
# icons. Nothing real is involved: `claude` and `gh` are stubs (the claude
# stub writes the heartbeat and transcript a real session would, then holds
# its state), names are generic, and the tmux theme is a neutral one with no
# hostname, so the picture is the same on every machine and leaks nothing.
#
# Runs entirely on a private tmux server (TMUX_TMPDIR), HOME and forest under
# /tmp, driven only through tu, and removes all of it on exit — the caller's
# tmux and forestui are never touched. Run it after a visible UI change, and
# commit the new PNG with that change.

set -euo pipefail
trap 'echo "readme-screenshot: failed at line $LINENO: $BASH_COMMAND" >&2' ERR

CHECKOUT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
OUT="${1:-$CHECKOUT/doc/screenshot_small.png}"
SESS="fui-readme-shot"
COLS=150
ROWS=52

for tool in tu jq git tmux cargo; do
  command -v "$tool" >/dev/null 2>&1 || { echo "missing: $tool" >&2; exit 1; }
done
# tu 1.6.0 draws the spinner glyphs (◐◓◑◒, braille) and the dimmed tab tags
# with its own fonts. An older tu draws boxes and full-brightness tags, and
# would commit them into the README.
TU_VERSION="$(tu --version | awk '{print $2}')"
if [ "$(printf '%s\n1.6.0\n' "$TU_VERSION" | sort -V | head -1)" != "1.6.0" ]; then
  echo "tu $TU_VERSION is too old: 1.6.0 or newer draws the spinner glyphs (tu self update)" >&2
  exit 1
fi

echo "Building forestui from $CHECKOUT ..."
(cd "$CHECKOUT" && cargo build --release --quiet)
FUI="$CHECKOUT/target/release/forestui"

# A fixed path, because the detail pane prints it: a random mktemp name
# would change the picture on every run. Marked, so a leftover from an
# interrupted run is recognised as ours and replaced — and anything else at
# that path is refused, never deleted.
ROOT="/tmp/forest-demo"
MARKER="$ROOT/.forestui-readme-scene"
if [ -e "$ROOT" ]; then
  if [ -f "$MARKER" ] && [ -O "$ROOT" ] && [ ! -L "$ROOT" ]; then
    rm -rf "$ROOT"
  else
    echo "$ROOT exists and is not a scene this script made; move it away first." >&2
    exit 1
  fi
fi
mkdir -p "$ROOT"
touch "$MARKER"
TMUXDIR="$ROOT/.tmux"
HOME_DIR="$ROOT/.home"
FOREST="$ROOT"
SRC="$ROOT/.src"
BIN="$ROOT/.bin"
mkdir -p "$TMUXDIR" "$HOME_DIR/.config/forestui" "$HOME_DIR/.claude" "$FOREST" "$SRC" "$BIN"

cleanup() {
  tu kill --name "$SESS" >/dev/null 2>&1 || true
  # Stop the private server through tu, naming its socket outright with TMUX
  # stripped, so nothing can reach the caller's own tmux.
  tu run --name "$SESS-kill" -- env -u TMUX -u TMUX_PANE \
    tmux -S "$TMUXDIR/tmux-$(id -u)/default" kill-server >/dev/null 2>&1 || true
  sleep 1
  tu kill --name "$SESS-kill" >/dev/null 2>&1 || true
  rm -rf "$ROOT"
}
trap cleanup EXIT

# --- repositories and worktrees -------------------------------------------
gc() { git -c user.name=dev -c user.email=dev@example.invalid "$@"; }
repo() { # name
  git -C "$SRC" init -q -b main "$1"
  printf '# %s\n' "$1" > "$SRC/$1/README.md"
  git -C "$SRC/$1" add -A
  gc -C "$SRC/$1" commit -q -m "initial"
}
worktree() { # repo name
  mkdir -p "$FOREST/$1"
  git -C "$SRC/$1" worktree add -q "$FOREST/$1/$2" -b "feat/$2"
}
mkdir -p "$SRC"
repo api; worktree api auth; worktree api limits
repo web; worktree web darkmode; worktree web i18n
repo infra
# A workspace (issue #74): a plain folder of repositories, shown as a tree —
# `billing` with a worktree where forestui puts them,
# <forest>/<workspace>/<repo>/<name>. forestui finds both on its first scan.
WORK="$ROOT/work/platform"
mkdir -p "$WORK"
for child in billing search; do
  git -C "$WORK" init -q -b main "$child"
  printf '# %s\n' "$child" > "$WORK/$child/README.md"
  git -C "$WORK/$child" add -A
  gc -C "$WORK/$child" commit -q -m "initial"
done
mkdir -p "$FOREST/platform/billing"
git -C "$WORK/billing" worktree add -q "$FOREST/platform/billing/events" -b feat/events
jq -n --arg src "$SRC" --arg work "$WORK" '{repositories: [
  {name: "api", source_path: ($src + "/api"), worktrees: []},
  {name: "web", source_path: ($src + "/web"), worktrees: []},
  {name: "infra", source_path: ($src + "/infra"), worktrees: []}],
  workspaces: [{name: "platform", path: $work}]}' \
  > "$FOREST/.forestui-config.json"

# --- earlier sessions, so the cards have history ---------------------------
project_dir() { # path -> the transcript folder Claude would use for it
  printf '%s/.claude/projects/%s' "$HOME_DIR" \
    "$(cd "$1" && pwd -P | LC_ALL=C sed 's/[^a-zA-Z0-9]/-/g')"
}
old_session() { # path id hours-ago prompt reply
  local dir ts
  dir="$(project_dir "$1")"
  mkdir -p "$dir"
  ts="$(date -u -d "-$3 hours" +%Y-%m-%dT%H:%M:%SZ 2>/dev/null || date -u -v-"$3"H +%Y-%m-%dT%H:%M:%SZ)"
  jq -n -c --arg ts "$ts" --arg p "$4" --arg r "$5" --arg id "$2" \
    '{type:"user",sessionId:$id,timestamp:$ts,message:{role:"user",content:$p}},
     {type:"assistant",sessionId:$id,timestamp:$ts,message:{role:"assistant",content:[{type:"text",text:$r}]}},
     {type:"custom-title",sessionId:$id,customTitle:"token-refresh"}' > "$dir/$2.jsonl"
}
old_session "$FOREST/api/auth" "0b1c2d3e-0000-4000-8000-000000000001" 3 \
  "Add refresh-token rotation to the session store" \
  "Rotation is in: tokens are single-use now, with a 30s grace window."

# --- stubs -----------------------------------------------------------------
# A scene line per window name: state, the prompt, and Claude's reply.
cat > "$ROOT/scene.txt" <<'SCENE'
api:auth|working|Move the auth middleware onto the new session store|Reading the middleware and its tests first.
api:limits|permission|Add per-client rate limits with a sliding window|I need to run the benchmark to pick the window size.
web:darkmode|done|Make dark mode follow the system setting|Done: the theme now follows prefers-color-scheme.
web:i18n|question|Extract the remaining strings for translation|Which locale should be the fallback?
infra|error|Bump the Terraform providers|
platform|working|Roll the new billing events out to search|Reading both services' event schemas first.
platform:billing:events|done|Publish invoice events through the outbox|Done: invoices now publish through the outbox.
SCENE

# The claude stub: writes the transcript and heartbeat a real session would
# for its window, moves through to its scene state, then holds it. Stays a
# shell process named `claude`, which is what forestui's liveness check sees.
cat > "$BIN/claude" <<'STUB'
#!/bin/sh
if [ "$1" = "--help" ]; then
  echo "  --remote-control [name]  Start an interactive session with Remote Control enabled"
  exit 0
fi
sid=""; name=""
while [ $# -gt 0 ]; do
  case "$1" in
    --session-id | -r) sid="$2"; shift ;;
    -n) name="$2"; shift ;;
  esac
  shift
done
line=$(grep -F "$name|" "$SCENE" | head -1)
state=$(printf '%s' "$line" | cut -d'|' -f2)
prompt=$(printf '%s' "$line" | cut -d'|' -f3)
reply=$(printf '%s' "$line" | cut -d'|' -f4)
cwd=$(pwd -P)
tdir="$HOME/.claude/projects/$(printf '%s' "$cwd" | LC_ALL=C sed 's/[^a-zA-Z0-9]/-/g')"
mkdir -p "$tdir" "$HOME/.config/forestui/live"
ts=$(date -u +%Y-%m-%dT%H:%M:%SZ)
{
  jq -n -c --arg ts "$ts" --arg p "$prompt" --arg id "$sid" \
    '{type:"user",sessionId:$id,timestamp:$ts,message:{role:"user",content:$p}}'
  [ -n "$reply" ] && jq -n -c --arg ts "$ts" --arg r "$reply" --arg id "$sid" \
    '{type:"assistant",sessionId:$id,timestamp:$ts,message:{role:"assistant",content:[{type:"text",text:$r}]}}'
  jq -n -c --arg id "$sid" --arg n "$name" '{type:"custom-title",sessionId:$id,customTitle:$n}'
} > "$tdir/$sid.jsonl"
beat() { # status seq
  jq -n -c --arg sid "$sid" --argjson pid "$$" --arg pane "${TMUX_PANE:-}" --arg cwd "$cwd" \
    --arg status "$1" --argjson seq "$2" --argjson agents "$agents" \
    '{session_id:$sid,pid:$pid,tmux_pane:$pane,cwd:$cwd,status:$status,seq:$seq,agents:$agents}' \
    > "$HOME/.config/forestui/live/.$sid.tmp"
  mv "$HOME/.config/forestui/live/.$sid.tmp" "$HOME/.config/forestui/live/$sid.json"
}
agents='[]'
[ "$name" = "api:auth" ] && agents='[{"id":"a1","type":"Explore"},{"id":"a2","type":"Explore"}]'
printf '%s\n' "claude (README scene) — $name: $state"
beat working 1
case "$state" in
  working) ;;
  # Finishing is staged after the window has been left, so it is news to
  # nobody watching — the tick of a turn that ended out of sight.
  done | error) sleep 6; beat "$state" 2 ;;
  *) sleep 2; beat "$state" 2 ;;
esac
while :; do sleep 3600; done
STUB
cat > "$BIN/gh" <<'GH'
#!/bin/sh
case "$1 $2" in
  "auth status") echo "Logged in to github.com as forest-dev"; exit 0 ;;
  "api user") echo "forest-dev"; exit 0 ;;
  "issue list") echo "[]"; exit 0 ;;
esac
exit 1
GH
chmod +x "$BIN/claude" "$BIN/gh"

# --- a neutral look: no hostname, no clock -------------------------------
cat > "$HOME_DIR/.tmux.conf" <<'TMUX'
set -g base-index 1
set -g status-style bg=colour236,fg=colour250
set -g status-left '#[bg=colour29,fg=colour231,bold] forestui #[default] '
set -g status-left-length 20
set -g status-right ''
setw -g window-status-format ' #I:#W '
setw -g window-status-current-format ' #I:#W '
setw -g window-status-current-style bg=colour29,fg=colour231,bold
TMUX
printf '{"remote_control": false}\n' > "$HOME_DIR/.config/forestui/settings.json"
touch "$HOME_DIR/.hushlogin"

# --- stage the scene ---------------------------------------------------------
tu kill --name "$SESS" >/dev/null 2>&1 || true
tu run --name "$SESS" --size "${COLS}x${ROWS}" \
  --env TMUX_TMPDIR="$TMUXDIR" --env HOME="$HOME_DIR" \
  --env CLAUDE_CONFIG_DIR="$HOME_DIR/.claude" --env SCENE="$ROOT/scene.txt" \
  --env PATH="$BIN:$(dirname "$(command -v tmux)"):$(dirname "$(command -v jq)"):/usr/bin:/bin" \
  --env SHELL=/bin/sh --env FORESTUI_NO_AUTO_UPDATE=1 \
  -- env -u TMUX -u TMUX_PANE -u ZDOTDIR -u HISTFILE "$FUI" --no-self-update "$FOREST" >/dev/null
tu wait --name "$SESS" --text "MAIN REPOSITORY" --timeout 30000 >/dev/null

press() { tu press --name "$SESS" "$@" >/dev/null; }
screen() { tu screenshot --name "$SESS" --json | jq -r .content; }
# Select a sidebar row by what the detail pane then says, not by position:
# the sidebar's order is the app's to decide.
select_pane() { # regex the detail header must match
  # Enough steps for every row: the workspace's tree made the list longer.
  for _ in $(seq 14); do press Up; done
  sleep 1
  for _ in $(seq 14); do
    # The detail pane loads a moment after the selection moves.
    for _ in 1 2 3 4 5 6; do
      # Captured first: with pipefail, `screen | grep -q` fails on a match
      # (grep exits early and the writer dies of SIGPIPE).
      local text
      text="$(screen)"
      grep -Eq "$1" <<<"$text" && return 0
      sleep 0.3
    done
    press Down
  done
  echo "could not find a sidebar row for: $1 — the screen was:" >&2
  screen >&2
  return 1
}
open_claude() { # detail regex
  select_pane "$1"
  press n
  sleep 2.5
  # Back to forestui, so the windows are left before their turns finish.
  press Ctrl+B 1
  sleep 0.8
}
open_claude 'Worktree: +auth'       # working
open_claude 'Worktree: +limits'     # needs permission
open_claude 'Worktree: +darkmode'   # finishes out of sight
open_claude 'Worktree: +i18n'       # asks a question
open_claude 'Repository: +infra( |$)' # fails out of sight
open_claude 'Workspace: +platform'  # a workspace, working at its root
open_claude 'Worktree: +events'     # a workspace repository's worktree, done
select_pane 'Worktree: +auth'       # its live card is spinning
# Let the staged turns finish and the startup toasts expire.
sleep 9

mkdir -p "$(dirname "$OUT")"
tu screenshot --name "$SESS" --png --no-cursor -o "$OUT" >/dev/null
echo "Wrote $OUT"
