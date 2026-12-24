#!/usr/bin/env bash
# sandbox.sh — run this checkout's forestui hands-on, fully sandboxed.
#
#   usage: scripts/sandbox.sh [--repo <path>]... [--workspace <path>]... [--keep]
#          scripts/sandbox.sh --cleanup <sandbox-dir>
#
# For trying a branch by hand: real tmux, real Claude sessions, your own tmux
# look — without going anywhere near the forestui you are running right now.
# Run it from a NEW terminal tab, outside tmux. It builds the checkout it
# lives in, then starts that forestui on a private everything:
#
#   - its own tmux server (TMUX_TMPDIR) — your live tmux, your running
#     forestui and their Claude tabs are never touched;
#   - its own HOME and Claude config directory, holding only your Claude
#     login (see below) and a copy of your global Claude state
#     (`~/.claude.json`, minus your project list and MCP servers). Anything the
#     build writes — its settings, the Claude plugin it installs by itself,
#     heartbeats, transcripts — lands in the sandbox, never in your real
#     `~/.claude` or `~/.config/forestui`;
#   - your `~/.tmux.conf` and git identity, so the bars look like yours and
#     commits are yours; your shell dotfiles stay out (a one-line prompt marks
#     every shell `[sandbox]`);
#   - a throwaway forest. By default it holds a demo repository with two
#     worktrees. `--repo <path>` (repeatable) clones a real repository in
#     instead — a clone, so the original is never touched;
#   - a workspace (a plain folder of repositories, issue #74), shown as a
#     tree of the repositories inside it. By default a demo one, `acme`,
#     holding the repositories `api` (with one worktree, so all three levels
#     show) and `web` and a plain folder `notes`. `--workspace <path>` (repeatable) stages a real one
#     instead: every direct child that is a git repository is cloned in, every
#     other direct child folder is created empty — again, the original is
#     never touched;
#   - a script, `<sandbox>/second`, that starts a second forestui in another
#     terminal tab, on an empty forest of its own: for what two running at once
#     share.
#
# Every repository, worktree and workspace folder (with its children) the
# sandbox starts with is pre-trusted in Claude, so no folder-trust dialog stops a session there. Claude trusts
# folder by folder, so a worktree you create while testing asks once, exactly
# as it would outside the sandbox. Run Claude as you normally would; Remote
# Control is off so sandbox sessions do not show up on your phone.
#
# When this tab detaches (or you close it) the sandbox tmux server is killed
# and every file — including any copied credentials — is deleted. If another
# terminal is still attached to the sandbox, it is left running and the script
# prints the `--cleanup <dir>` command that finishes the job. `--keep` leaves
# the directory behind for inspection.
#
# Your Claude login. Best: a long-lived token in
# `~/.config/forestui-dev/sandbox-oauth-token` (mode 600) — the token alone,
# as `claude setup-token` prints it (not the text around it), kept outside `~/.config/forestui` so removing
# forestui's config keeps it. The sandbox hands it to Claude as
# CLAUDE_CODE_OAUTH_TOKEN and copies no credentials at all: such a token has
# no refresh token, so nothing in here can rotate your real login. Without
# that file, your login is a *copy* of `~/.claude/.credentials.json`: a
# sandbox session that refreshes its token refreshes the copy, and if your
# account rotates refresh tokens your real sessions may then need one /login.
#
# The plugin is not installed by this script: the checkout's forestui
# installs its own version by itself on start, the same automatic install a
# release does (a source build only does that when FORESTUI_PLUGIN_AUTO_INSTALL
# is set, which the sandbox does).
#
# Driving it from a tool (tu): strip any CLAUDE_* variables a surrounding
# Claude session would leak, and clean up with `--cleanup <dir>` using the
# directory this run printed — never a glob, another sandbox may be in use.

set -euo pipefail
# A failing step must say so instead of ending the script silently.
trap 'echo "sandbox: failed at line $LINENO: $BASH_COMMAND" >&2' ERR

KEEP=0
CLEANUP=""
REPOS=()
WORKSPACES=()
# Counted apart from the arrays: under bash 3.2 (macOS's /bin/bash) with
# `set -u`, even asking an empty array its length is an error.
NREPOS=0
NWORKSPACES=0
while [ $# -gt 0 ]; do
  case "$1" in
    --keep) KEEP=1 ;;
    --cleanup) CLEANUP="${2:?--cleanup needs the sandbox directory}"; shift ;;
    --repo) REPOS+=("${2:?--repo needs a path}"); NREPOS=$((NREPOS + 1)); shift ;;
    --workspace) WORKSPACES+=("${2:?--workspace needs a path}"); NWORKSPACES=$((NWORKSPACES + 1)); shift ;;
    -h | --help) sed -n '2,63p' "$0"; exit 0 ;;
    *) echo "unknown argument: $1" >&2; exit 2 ;;
  esac
  shift
done

# The sandbox server only: an explicit socket path can never reach the
# user's own server, whatever the environment says.
sandbox_socket() { printf '%s/tmux/tmux-%s/default' "$1" "$(id -u)"; }

# Marks a directory as one this script made — `--cleanup` refuses anything
# without it, so a mistyped or crafted path can never become an `rm -rf`.
MARKER=".fui-sandbox"

# A Claude still exiting from the killed server can write into the tree while it is
# being removed, or make it again right after. The marker is gone by then, and
# `--cleanup` would refuse what is left: so only gone for a second is gone.
remove_tree() {
  local try
  for try in 1 2 3 4 5 6; do
    rm -rf "$1" 2>/dev/null || true
    sleep 1
    [ -e "$1" ] || return 0
  done
}

if [ -n "$CLEANUP" ]; then
  if [ -L "$CLEANUP" ] || [ ! -d "$CLEANUP" ]; then
    echo "not a sandbox: $CLEANUP" >&2
    exit 2
  fi
  resolved="$(cd "$CLEANUP" && pwd -P)"
  # macOS resolves /tmp to /private/tmp.
  if ! printf '%s' "$resolved" | grep -Eq '^(/private)?/tmp/fui-sandbox\.[A-Za-z0-9]{6}$' \
    || [ ! -O "$resolved" ] || [ ! -f "$resolved/$MARKER" ] || [ -L "$resolved/tmux" ]; then
    echo "not a sandbox: $CLEANUP" >&2
    exit 2
  fi
  sock="$(sandbox_socket "$resolved")"
  [ -S "$sock" ] && tmux -S "$sock" kill-server >/dev/null 2>&1 || true
  remove_tree "$resolved"
  [ -e "$resolved" ] && { echo "could not remove $resolved" >&2; exit 1; }
  echo "Removed $resolved"
  exit 0
fi

if [ -n "${TMUX:-}" ]; then
  echo "Run this from a terminal tab outside tmux: it starts its own tmux server." >&2
  exit 1
fi

CHECKOUT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
REAL_HOME="$HOME"
for tool in jq git tmux claude cargo; do
  command -v "$tool" >/dev/null 2>&1 || { echo "missing: $tool" >&2; exit 1; }
done
# The login: a setup token if there is one (nothing to refresh, so nothing
# to rotate), else a copy of the login file. On macOS the login lives in the
# Keychain, which a private config directory cannot see: without a token,
# Claude there will ask you to /login once inside the sandbox.
TOKEN_FILE="$REAL_HOME/.config/forestui-dev/sandbox-oauth-token"
TOKEN=""
if [ -f "$TOKEN_FILE" ]; then
  # Readable by anyone else is a leaked token; refuse rather than use it.
  # `-L`: a link is judged by the file it points to.
  if [ "$(ls -lnL "$TOKEN_FILE" | cut -c5-10)" != "------" ]; then
    echo "$TOKEN_FILE is readable by others; run: chmod 600 $TOKEN_FILE" >&2
    exit 1
  fi
  # The token itself, wherever it sits in the file: a paste of
  # `claude setup-token`'s whole output still yields just the token. An empty
  # file is no token (the copied login is used); text with no token in it is
  # a mistake worth stopping for.
  TOKEN="$(grep -o 'sk-ant-[A-Za-z0-9_-]*' "$TOKEN_FILE" | head -1 || true)"
  if [ -z "$TOKEN" ] && grep -q '[^[:space:]]' "$TOKEN_FILE"; then
    echo "$TOKEN_FILE holds no token (sk-ant-…)" >&2
    exit 1
  fi
fi
if [ -z "$TOKEN" ]; then
  echo "note: no sandbox token — copying your login, which a sandbox Claude may refresh." >&2
  echo "      For a token that cannot touch your real login: run claude setup-token, then save" >&2
  echo "      the token it prints (only the token, mode 600) to $TOKEN_FILE" >&2
  if [ ! -f "$REAL_HOME/.claude/.credentials.json" ]; then
    echo "note: no ~/.claude/.credentials.json — Claude in the sandbox will ask you to log in." >&2
  fi
fi
for repo in ${REPOS[@]+"${REPOS[@]}"}; do
  git -C "$repo" rev-parse --git-dir >/dev/null 2>&1 || { echo "not a git repository: $repo" >&2; exit 1; }
done
for ws in ${WORKSPACES[@]+"${WORKSPACES[@]}"}; do
  [ -d "$ws" ] || { echo "not a directory: $ws" >&2; exit 1; }
  # forestui itself refuses a git folder as a workspace (issue #74 D8).
  [ -e "$ws/.git" ] && { echo "a git repository, not a workspace (use --repo): $ws" >&2; exit 1; }
done

echo "Building forestui from $CHECKOUT ($(git -C "$CHECKOUT" rev-parse --abbrev-ref HEAD)) ..."
(cd "$CHECKOUT" && cargo build --release --quiet)
FUI="$CHECKOUT/target/release/forestui"

# Short: tmux refuses long socket paths.
ROOT="$(mktemp -d /tmp/fui-sandbox.XXXXXX)"
chmod 700 "$ROOT"
touch "$ROOT/$MARKER"
SOCKDIR="$ROOT/tmux"
SBHOME="$ROOT/home"
CLAUDE_DIR="$SBHOME/.claude"
FOREST="$ROOT/forest"
SRC="$ROOT/src"
WORK="$ROOT/work"
mkdir -p "$SOCKDIR" "$CLAUDE_DIR" "$FOREST" "$SRC" "$WORK" "$SBHOME/.config/forestui"

cleanup() {
  local sock
  sock="$(sandbox_socket "$ROOT")"
  # Another terminal still attached (`tmux attach` from a second tab): the
  # sandbox is in use, so leave it running rather than pull it out from
  # under that terminal. forestui's own control-mode connection is a client
  # too, and not a person. Closing this tab runs this the moment SIGHUP
  # lands, while this tab's own client may not have gone yet — so it gets a
  # second to leave before anyone counts as "elsewhere".
  local tries=0
  while [ -S "$sock" ] && tmux -S "$sock" list-clients -F '#{?client_control_mode,,x}' 2>/dev/null | grep -q x; do
    tries=$((tries + 1))
    if [ "$tries" -ge 10 ]; then
      echo "Sandbox still attached elsewhere; finish with: $0 --cleanup $ROOT"
      return
    fi
    sleep 0.1 2>/dev/null || sleep 1
  done
  [ -S "$sock" ] && tmux -S "$sock" kill-server >/dev/null 2>&1 || true
  if [ "$KEEP" = 1 ]; then
    if [ -f "$CLAUDE_DIR/.credentials.json" ]; then
      echo "Sandbox kept at $ROOT (contains a copy of your Claude credentials — delete it when done)."
    else
      echo "Sandbox kept at $ROOT."
    fi
  else
    remove_tree "$ROOT"
  fi
}
trap cleanup EXIT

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

# --- forestui: settings ----------------------------------------------------
cat > "$SBHOME/.config/forestui/settings.json" <<'JSON'
{ "remote_control": false }
JSON

# --- the forest ------------------------------------------------------------
repos_json="[]"
add_repo() { # name source_path
  repos_json="$(printf '%s' "$repos_json" | jq --arg name "$1" --arg src "$2" \
    '. + [{name: $name, source_path: $src, worktrees: []}]')"
}
if [ "$NREPOS" -eq 0 ]; then
  demo="$SRC/demo"
  git -C "$SRC" init -q -b main demo
  printf '# demo\n\nA throwaway repository for trying forestui.\n' > "$demo/README.md"
  printf 'def add(a, b):\n    return a + b\n' > "$demo/calc.py"
  git -C "$demo" add -A
  git -C "$demo" -c user.name=sandbox -c user.email=sandbox@example.invalid commit -q -m "initial"
  mkdir -p "$FOREST/demo"
  git -C "$demo" worktree add -q "$FOREST/demo/feature-a" -b feat/feature-a
  git -C "$demo" worktree add -q "$FOREST/demo/feature-b" -b feat/feature-b
  add_repo demo "$demo"
else
  for repo in ${REPOS[@]+"${REPOS[@]}"}; do
    name="$(basename "$(cd "$repo" && pwd)")"
    echo "Cloning $repo into the sandbox ..."
    git clone -q --no-hardlinks "$repo" "$SRC/$name"
    add_repo "$name" "$SRC/$name"
  done
fi

workspaces_json="[]"
add_workspace() { # name path
  workspaces_json="$(printf '%s' "$workspaces_json" | jq --arg name "$1" --arg path "$2" \
    '. + [{name: $name, path: $path}]')"
}
# A tiny repository with one commit, for the demo workspace.
demo_repo() { # path readme-line
  git init -q -b main "$1"
  printf '%s\n' "$2" > "$1/README.md"
  git -C "$1" add -A
  git -C "$1" -c user.name=sandbox -c user.email=sandbox@example.invalid commit -q -m "initial"
}
if [ "$NWORKSPACES" -eq 0 ]; then
  acme="$WORK/acme"
  mkdir -p "$acme/notes"
  demo_repo "$acme/api" "# api — a demo service inside the acme workspace"
  demo_repo "$acme/web" "# web — a demo frontend inside the acme workspace"
  printf 'Plain notes, not a repository.\n' > "$acme/notes/todo.md"
  # Where forestui puts a workspace repository's worktrees:
  # <forest>/<workspace>/<repo>/<name>. forestui finds it on its first scan.
  mkdir -p "$FOREST/acme/api"
  git -C "$acme/api" worktree add -q "$FOREST/acme/api/feature-c" -b feat/feature-c
  add_workspace acme "$acme"
else
  for ws in ${WORKSPACES[@]+"${WORKSPACES[@]}"}; do
    name="$(basename "$(cd "$ws" && pwd)")"
    # Two folders of the same name stage side by side, not into each other.
    target="$WORK/$name"
    n=2
    while [ -e "$target" ]; do target="$WORK/$name-$n"; n=$((n + 1)); done
    name="$(basename "$target")"
    echo "Staging workspace $ws into the sandbox ..."
    mkdir -p "$target"
    for child in "$ws"/*/; do
      [ -d "$child" ] || continue
      child_name="$(basename "$child")"
      if git -C "$child" rev-parse --show-toplevel 2>/dev/null | grep -qxF "$(cd "$child" && pwd -P)"; then
        git clone -q --no-hardlinks "$child" "$target/$child_name"
      else
        mkdir -p "$target/$child_name"
      fi
    done
    add_workspace "$name" "$target"
  done
fi
jq -n --argjson repos "$repos_json" --argjson workspaces "$workspaces_json" \
  '{repositories: $repos, workspaces: $workspaces}' > "$FOREST/.forestui-config.json"

# --- Claude: your login, a clean config ------------------------------------
if [ -z "$TOKEN" ] && [ -f "$REAL_HOME/.claude/.credentials.json" ]; then
  install -m 600 "$REAL_HOME/.claude/.credentials.json" "$CLAUDE_DIR/.credentials.json"
fi
GLOBAL="{}"
[ -f "$REAL_HOME/.claude.json" ] && GLOBAL="$(cat "$REAL_HOME/.claude.json")"
# Trust every repository and worktree the sandbox starts with (Claude trusts
# folder by folder); drop your project list and MCP servers.
trusted="$(
  for repo in "$SRC"/*; do git -C "$repo" worktree list --porcelain | sed -n 's/^worktree //p'; done
  # Each workspace, its direct children and their worktrees: a session can
  # start at any node of the tree, and Claude trusts folder by folder.
  for ws in "$WORK"/*/; do
    [ -d "$ws" ] || continue
    (cd "$ws" && pwd -P)
    # `|| continue`, not `&&`: with no subfolder the glob stays literal, and
    # a failing last test would fail this whole substitution under `set -e`.
    for child in "$ws"*/; do
      [ -d "$child" ] || continue
      (cd "$child" && pwd -P)
      if [ -e "$child/.git" ]; then
        git -C "$child" worktree list --porcelain | sed -n 's/^worktree //p'
      fi
    done
  done
)"
trusted="$(printf '%s\n' "$trusted" | sed '/^$/d' | jq -R . | jq -s .)"
printf '%s' "$GLOBAL" | jq --argjson paths "$trusted" '
  del(.mcpServers)
  | .projects = ($paths | map({key: ., value: {hasTrustDialogAccepted: true}}) | from_entries)' \
  > "$CLAUDE_DIR/.claude.json"
chmod 600 "$CLAUDE_DIR/.claude.json"
cp "$CLAUDE_DIR/.claude.json" "$SBHOME/.claude.json"
# Carry over the one-time "YOLO mode" acceptance if you gave it, so the YOLO
# button does not stop at Claude's bypass-permissions warning in here.
SKIP_DANGEROUS="false"
if [ -f "$REAL_HOME/.claude/settings.json" ]; then
  SKIP_DANGEROUS="$(jq -r '.skipDangerousModePermissionPrompt // false' "$REAL_HOME/.claude/settings.json" 2>/dev/null || echo false)"
fi
# Without `tui`, a new config opens on a dialog offering the fullscreen renderer.
# Enter accepts it and restarts Claude, and some versions lose what was typed.
TUI="$(jq -r '.tui // empty' "$REAL_HOME/.claude/settings.json" 2>/dev/null || true)"
jq -n --argjson skip "${SKIP_DANGEROUS:-false}" --arg tui "${TUI:-fullscreen}" \
  '{skipDangerousModePermissionPrompt: $skip, tui: $tui}' \
  > "$CLAUDE_DIR/settings.json"

# Everything below runs with the sandbox environment, and without anything a
# surrounding Claude session or your shell setup would leak into it. A token
# of our own is set after the strip list is made — so an older one in this
# shell's environment must not be on that list, or it would strip ours too.
if [ -n "$TOKEN" ]; then unset CLAUDE_CODE_OAUTH_TOKEN; fi
sandbox_env=(
  env
  -u TMUX -u TMUX_PANE
  # Pointers into your own files: shell dotfiles (ZDOTDIR, Oh My Zsh), a
  # history file (forestui pushes each Claude command into the shell's
  # history), and XDG locations other tools would write to.
  -u ZDOTDIR -u ZSH -u ZSH_CUSTOM -u HISTFILE
  -u XDG_CONFIG_HOME -u XDG_DATA_HOME -u XDG_STATE_HOME -u XDG_CACHE_HOME
  $(env | grep -Eo '^(CLAUDE[A-Z_]*|AI_AGENT)=' | sed 's/=$//; s/^/-u /' || true)
  HOME="$SBHOME"
  CLAUDE_CONFIG_DIR="$CLAUDE_DIR"
  TMUX_TMPDIR="$SOCKDIR"
  FORESTUI_NO_AUTO_UPDATE=1
  # No Claude update either: it would download into a sandbox that may be gone.
  DISABLE_AUTOUPDATER=1
  # This source build installs its own plugin by itself, as a release would.
  FORESTUI_PLUGIN_AUTO_INSTALL=1
)
# The second forestui. Its Claude tabs get the login from the tmux server, which
# this one starts, so the script needs no token.
printf '#!/bin/sh\nexec %s--no-self-update %q\n' \
  "$(printf '%q ' "${sandbox_env[@]}" "$FUI")" "$ROOT/forest2" > "$ROOT/second"
chmod 700 "$ROOT/second"

# The token goes in through the environment, after the CLAUDE_* strip above
# was worked out — never on a command line, where `ps` would show it.
if [ -n "$TOKEN" ]; then
  export CLAUDE_CODE_OAUTH_TOKEN="$TOKEN"
fi

cat <<EOF

  Sandbox ready at $ROOT
  forestui from $CHECKOUT, on a private tmux server — your own tmux is untouched.

  Open a Claude window with n (or y for YOLO) and use it as you normally would.
  The workspace (📁, below the repositories) folds open onto its repositories;
  each node starts Claude in its own folder.
  For a second forestui, on another forest but with the same settings, run this in
  another terminal tab, outside tmux:  $ROOT/second
  Quit forestui with q, then detach (or close the tab) to clean everything up.

EOF
"${sandbox_env[@]}" "$FUI" --no-self-update "$FOREST" || true
