#!/usr/bin/env bash
# An isolated place to run forestui under `tu`: its own HOME, Claude config, tmux
# server, forest and stubbed `claude`, `gh` and editors. Nothing here can reach the
# developer's tmux, settings, forest or Claude sessions.
#
#   fixture.sh new                          make one and print its folder, <dir>
#   fixture.sh up <dir> [name] [forest]     start forestui in it on <dir>/<forest>
#                                           (forest), and print its tu session:
#                                           <name> (fui) and the fixture's suffix
#   fixture.sh shell <dir> [name]           a shell in it (sh), the same way; tmux
#                                           commands typed there reach the fixture's
#                                           server only
#   fixture.sh down <dir>                   stop all of it and delete <dir>
#
# FUI_BIN is the build to run, target/debug/forestui of this checkout by default.
# FUI_SIZE is the terminal's size, 140x45 by default.
set -euo pipefail

here="$(cd "$(dirname "${BASH_SOURCE[0]}")/../../.." && pwd -P)"
bin="${FUI_BIN:-$here/target/debug/forestui}"
size="${FUI_SIZE:-140x45}"
usage() { sed -n '2,17p' "$0"; exit 1; }

# Only a folder this script made: `down` deletes it.
fixture() {
  [ -n "${1:-}" ] && [ -f "$1/.forestui-fixture" ] || { echo "not a fixture: ${1:-}" >&2; exit 1; }
  (cd "$1" && pwd -P)
}

# start <dir> <name> <command...>: tu's daemon has an environment of its own, so
# everything is passed by hand. tmux reads $TMUX before TMUX_TMPDIR. tu's session
# names are shared by everyone on the machine, hence the suffix.
start() {
  local dir="$1" name="$2-${1##*.}"; shift 2
  tu run --name "$name" --size "$size" --cwd "$dir" \
    --env "HOME=$dir/home" --env "CLAUDE_CONFIG_DIR=$dir/home/.claude" \
    --env "TMUX_TMPDIR=$dir/tmux" --env "PATH=$dir/bin:/usr/local/bin:/opt/homebrew/bin:/usr/bin:/bin" \
    --env SHELL=/bin/sh -- env -u TMUX -u TMUX_PANE \
    -u XDG_CONFIG_HOME -u XDG_DATA_HOME -u XDG_STATE_HOME -u XDG_CACHE_HOME \
    -u ZDOTDIR -u HISTFILE -u ENV "$@" >/dev/null || return 1
  grep -qx "$name" "$dir/sessions" || echo "$name" >> "$dir/sessions"
  echo "$name"
}

case "${1:-}" in
  new)
    dir="$(mktemp -d "${TMPDIR:-/tmp}/fui-fixture.XXXXXX")"
    mkdir -p "$dir"/{home/.config/forestui,home/.claude,tmux,bin,src,forest}
    touch "$dir/.forestui-fixture" "$dir/sessions"
    printf '[user]\nname = Test\nemail = test@example.com\n' > "$dir/home/.gitconfig"
    # forestui asks `claude --help` once which flags it knows. Otherwise the stub
    # notes how it was started and stays alive as a process named `claude`.
    cat > "$dir/bin/claude" <<STUB
#!/bin/sh
[ "\$1" = --help ] && { echo "  --remote-control [name]"; exit 0; }
echo "claude \$*" | tee -a "$dir/claude.log"
while :; do sleep 600; done
STUB
    for stub in vim mc; do
      printf '#!/bin/sh\necho "%s $*"\nexec sleep 600\n' "$stub" > "$dir/bin/$stub"
    done
    printf '#!/bin/sh\nexit 1\n' > "$dir/bin/gh"
    chmod +x "$dir"/bin/*
    HOME="$dir/home" git init -q -b main "$dir/src/demo"
    HOME="$dir/home" git -C "$dir/src/demo" commit -q --allow-empty -m "first commit"
    echo "$dir"
    ;;
  up)
    dir="$(fixture "${2:-}")"; name="${3:-fui}"; forest="$dir/${4:-forest}"
    [ -x "$bin" ] || { echo "build it first: $bin" >&2; exit 1; }
    mkdir -p "$forest"
    name="$(start "$dir" "$name" "$bin" --no-self-update "$forest")"
    tu wait --name "$name" --text "forestui v" --timeout 15000 >/dev/null
    echo "$name"
    ;;
  shell)
    dir="$(fixture "${2:-}")"
    start "$dir" "${3:-sh}" /bin/sh
    ;;
  down)
    dir="$(fixture "${2:-}")"
    # `tu kill` ends the terminal, not the tmux server or the forestui in it. The
    # socket is named outright: this must never fall back to another server.
    sock="$dir/tmux/tmux-$(id -u)/default"
    if [ -S "$sock" ]; then
      start "$dir" fixture-stop tmux -S "$sock" kill-server >/dev/null
      for _ in $(seq 50); do pgrep -f "[-]-no-self-update $dir/" >/dev/null || break; sleep 0.1; done
    fi
    while read -r name; do tu kill --name "$name" >/dev/null 2>&1 || true; done < "$dir/sessions"
    if pgrep -fl "[-]-no-self-update $dir/"; then echo "still running, so $dir was kept" >&2; exit 1; fi
    rm -rf "$dir"
    ;;
  *) usage ;;
esac
