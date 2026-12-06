#!/usr/bin/env bash
# try-agent-status.sh — try this branch's forestui hands-on, fully sandboxed.
#
#   usage: scripts/try-agent-status.sh [--keep] [--model <model>]
#          scripts/try-agent-status.sh --cleanup <sandbox-dir>
#
# Run it from a NEW terminal tab, outside tmux. It builds the branch, then
# starts forestui on a private everything:
#
#   - its own tmux server (TMUX_TMPDIR) — your live tmux, your running
#     forestui and their Claude tabs are never touched;
#   - its own HOME and Claude config directory, holding only copies of your
#     Claude login (`~/.claude/.credentials.json`) and global Claude state
#     (`~/.claude.json`, minus your project list and MCP servers), so the
#     branch's plugin installs into the sandbox and never into your real
#     `~/.claude`;
#   - your `~/.tmux.conf` (and git identity), so the bars look like yours;
#   - a throwaway forest with one demo repository and two worktrees, already
#     marked trusted so Claude does not stop to ask.
#
# Real Claude sessions run in it, on your account. When this tab detaches (or
# you close it) the sandbox tmux server is killed and every file — including
# the copied credentials — is deleted. If another terminal is still attached
# to the sandbox, it is left running and the script says how to finish the
# cleanup later (`--cleanup <dir>`). `--keep` leaves the directory behind
# for inspection.
#
# `--model` passes a model to every Claude it starts (e.g. `haiku` to keep
# experiments cheap). Remote Control is off in the sandbox so its sessions
# do not show up on your phone.

set -euo pipefail
# A failing step must say so: a silent exit right after "Building" is what a
# terminal without any Claude variables used to get.
trap 'echo "try-agent-status: failed at line $LINENO: $BASH_COMMAND" >&2' ERR

KEEP=0
MODEL=""
CLEANUP=""
while [ $# -gt 0 ]; do
  case "$1" in
    --keep) KEEP=1 ;;
    --cleanup) CLEANUP="${2:?--cleanup needs the sandbox directory}"; shift ;;
    --model) MODEL="${2:?--model needs a value}"; shift ;;
    -h | --help) sed -n '2,30p' "$0"; exit 0 ;;
    *) echo "unknown argument: $1" >&2; exit 2 ;;
  esac
  shift
done

# The sandbox server only: an explicit socket path can never reach the
# user's own server, whatever the environment says.
sandbox_socket() { printf '%s/tmux/tmux-%s/default' "$1" "$(id -u)"; }

if [ -n "$CLEANUP" ]; then
  case "$CLEANUP" in /tmp/fui-try.*) ;; *) echo "not a sandbox: $CLEANUP" >&2; exit 2 ;; esac
  sock="$(sandbox_socket "$CLEANUP")"
  [ -S "$sock" ] && tmux -S "$sock" kill-server >/dev/null 2>&1 || true
  rm -rf "$CLEANUP"
  echo "Removed $CLEANUP"
  exit 0
fi

if [ -n "${TMUX:-}" ]; then
  echo "Run this from a terminal tab outside tmux: it starts its own tmux server." >&2
  exit 1
fi

REPO="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
REAL_HOME="$HOME"
for tool in jq git tmux claude cargo; do
  command -v "$tool" >/dev/null 2>&1 || { echo "missing: $tool" >&2; exit 1; }
done
[ -f "$REAL_HOME/.claude/.credentials.json" ] || {
  echo "No Claude login at ~/.claude/.credentials.json — run claude once and log in." >&2
  exit 1
}

echo "Building forestui from $REPO ..."
(cd "$REPO" && cargo build --release --quiet)
FUI="$REPO/target/release/forestui"

# Short: tmux refuses long socket paths.
ROOT="$(mktemp -d /tmp/fui-try.XXXXXX)"
chmod 700 "$ROOT"
SOCKDIR="$ROOT/tmux"
SBHOME="$ROOT/home"
CLAUDE_DIR="$SBHOME/.claude"
FOREST="$ROOT/forest"
SRC="$ROOT/src/demo"
mkdir -p "$SOCKDIR" "$CLAUDE_DIR" "$FOREST" "$SRC" "$SBHOME/.config/forestui"

cleanup() {
  local sock
  sock="$(sandbox_socket "$ROOT")"
  # Another terminal still attached (`tmux attach` from a second tab): the
  # sandbox is in use, so leave it running rather than pull it out from
  # under that terminal.
  # forestui's own control-mode connection is a client too, and not a person.
  if [ -S "$sock" ] && tmux -S "$sock" list-clients -F '#{?client_control_mode,,x}' 2>/dev/null | grep -q x; then
    echo "Sandbox still attached elsewhere; finish with: $0 --cleanup $ROOT"
    return
  fi
  [ -S "$sock" ] && tmux -S "$sock" kill-server >/dev/null 2>&1 || true
  if [ "$KEEP" = 1 ]; then
    echo "Sandbox kept at $ROOT (contains a copy of your Claude credentials — delete it when done)."
  else
    rm -rf "$ROOT"
  fi
}
trap cleanup EXIT

# --- Claude: your login, a clean config ------------------------------------
install -m 600 "$REAL_HOME/.claude/.credentials.json" "$CLAUDE_DIR/.credentials.json"
GLOBAL="{}"
[ -f "$REAL_HOME/.claude.json" ] && GLOBAL="$(cat "$REAL_HOME/.claude.json")"
# Trust the sandbox paths up front; drop your project list and MCP servers.
printf '%s' "$GLOBAL" | jq --arg src "$SRC" --arg forest "$FOREST" '
  del(.mcpServers)
  | .projects = {
      ($src): {hasTrustDialogAccepted: true},
      ($forest + "/demo/feature-a"): {hasTrustDialogAccepted: true},
      ($forest + "/demo/feature-b"): {hasTrustDialogAccepted: true}
    }' > "$CLAUDE_DIR/.claude.json"
chmod 600 "$CLAUDE_DIR/.claude.json"
cp "$CLAUDE_DIR/.claude.json" "$SBHOME/.claude.json"
# Carry over the one-time "YOLO mode" acceptance if you gave it, so the YOLO
# button does not stop at Claude's bypass-permissions warning in here.
SKIP_DANGEROUS="false"
if [ -f "$REAL_HOME/.claude/settings.json" ]; then
  SKIP_DANGEROUS="$(jq -r '.skipDangerousModePermissionPrompt // false' "$REAL_HOME/.claude/settings.json" 2>/dev/null || echo false)"
fi
jq -n --arg model "$MODEL" --argjson skip "${SKIP_DANGEROUS:-false}" '
  {skipDangerousModePermissionPrompt: $skip}
  + (if $model == "" then {} else {model: $model} end)' > "$CLAUDE_DIR/settings.json"

# --- your tmux look, your git identity, a quiet shell ----------------------
[ -f "$REAL_HOME/.tmux.conf" ] && cp "$REAL_HOME/.tmux.conf" "$SBHOME/.tmux.conf"
if [ -f "$REAL_HOME/.config/tmux/tmux.conf" ]; then
  mkdir -p "$SBHOME/.config/tmux"
  cp "$REAL_HOME/.config/tmux/tmux.conf" "$SBHOME/.config/tmux/tmux.conf"
fi
[ -f "$REAL_HOME/.gitconfig" ] && cp "$REAL_HOME/.gitconfig" "$SBHOME/.gitconfig"
# An empty HOME sends zsh into its first-run wizard and bash into nothing
# useful; a one-line rc for each gives a plain prompt instead.
printf "PROMPT='%%F{8}[sandbox]%%f %%~ %%# '\n" > "$SBHOME/.zshrc"
printf "PS1='[sandbox] \\\\w \\\\$ '\n" > "$SBHOME/.bashrc"
touch "$SBHOME/.hushlogin"

# --- forestui: settings and the plugin --------------------------------------
cat > "$SBHOME/.config/forestui/settings.json" <<'JSON'
{ "remote_control": false }
JSON

# --- a demo repository with two worktrees ------------------------------------
git -C "$SRC" init -q -b main
printf '# demo\n\nA throwaway repository for trying forestui.\n' > "$SRC/README.md"
printf 'def add(a, b):\n    return a + b\n' > "$SRC/calc.py"
git -C "$SRC" add -A
git -C "$SRC" -c user.name=sandbox -c user.email=sandbox@example.invalid commit -q -m "initial"
mkdir -p "$FOREST/demo"
git -C "$SRC" worktree add -q "$FOREST/demo/feature-a" -b feat/feature-a
git -C "$SRC" worktree add -q "$FOREST/demo/feature-b" -b feat/feature-b
jq -n --arg src "$SRC" '{repositories: [{name: "demo", source_path: $src, worktrees: []}]}' \
  > "$FOREST/.forestui-config.json"

# Everything below runs with the sandbox environment, and without any
# variable a surrounding Claude session would leak into the ones started here.
sandbox_env=(
  env
  -u TMUX -u TMUX_PANE
  # Shell config pointers would lead the sandbox's shells back into your own
  # dotfiles (ZDOTDIR), and Oh My Zsh with them.
  -u ZDOTDIR -u ZSH -u ZSH_CUSTOM
  $(env | grep -o '^\(CLAUDE[A-Z_]*\|AI_AGENT\)=' | sed 's/=$//; s/^/-u /' || true)
  HOME="$SBHOME"
  CLAUDE_CONFIG_DIR="$CLAUDE_DIR"
  TMUX_TMPDIR="$SOCKDIR"
  FORESTUI_NO_AUTO_UPDATE=1
)

"${sandbox_env[@]}" "$FUI" --claude-plugin install >/dev/null

cat <<EOF

  Sandbox ready at $ROOT
  Starting forestui on a private tmux server. Your own tmux is untouched.

  Try: select a worktree, press n (Claude) or y (YOLO), give it a prompt,
  switch away and watch the tab, the sidebar and the session card.
  Quit forestui with q, then detach (or close the tab) to clean up.

EOF
"${sandbox_env[@]}" "$FUI" --no-self-update "$FOREST" || true
