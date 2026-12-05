#!/bin/sh
# Record where a Claude session is running, so forestui can see sessions it
# did not start — a `claude -r <id>` typed into a hand-made tmux window, or a
# terminal with no tmux at all. The window-option stamp only covers windows
# forestui opened; this hook runs inside *every* session on the machine, which
# is the one vantage point that sees them all.
#
# Installed and removed by forestui; edits here are reported as drift rather
# than silently overwritten.
#
# One file per session under ~/.config/forestui/live/, written on SessionStart
# and refreshed on UserPromptSubmit (which also covers a plugin installed
# mid-session), removed on SessionEnd.
#
# The file also carries what the session is doing — `status`, one word per
# event — and `seq`, a counter bumped on every report so forestui can tell a
# repeated word ("working" again, after an Esc it noticed on screen) from no
# news at all. The plugin only reports; forestui decides what anything looks
# like. The file records the *claude* process
# id — found by walking up from this hook, which runs under a shell claude
# spawned and threw away — so forestui can tell a live session from a
# heartbeat a crash left behind: a dead pid, or a reused one that is not
# claude, reads as stale and is swept.
set -u

event="${1:-}"
input=$(cat)
[ -n "$event" ] || exit 0

# The session id comes out of the hook's JSON input, so this needs the same
# JSON parser the title sync needs. Without it, do nothing rather than guess.
command -v jq >/dev/null 2>&1 || exit 0

# The id names a file, so nothing but the characters a session id can contain
# survives — a hostile hook input must not traverse out of the live directory.
sid=$(printf '%s' "$input" | jq -r '.session_id // empty' 2>/dev/null | tr -cd 'a-zA-Z0-9-')
[ -n "$sid" ] || exit 0

dir="$HOME/.config/forestui/live"

if [ "$event" = "SessionEnd" ]; then
  rm -f "$dir/$sid.json" 2>/dev/null
  exit 0
fi

# The word each event reports. A question reaches us through the same
# PermissionRequest as an approval, told apart by the tool asking.
case "$event" in
  SessionStart | Notification) status=idle ;;
  UserPromptSubmit | PostToolUse | PostToolUseFailure | ElicitationResult) status=working ;;
  PermissionRequest)
    tool=$(printf '%s' "$input" | jq -r '.tool_name // empty' 2>/dev/null)
    if [ "$tool" = "AskUserQuestion" ]; then status=question; else status=permission; fi
    ;;
  Elicitation) status=question ;;
  Stop) status=done ;;
  StopFailure) status=error ;;
  *) exit 0 ;;
esac

mkdir -p "$dir" 2>/dev/null || exit 0

# Hooks of one session can overlap — a PostToolUse was seen running after the
# Stop of the same turn — so every read-decide-write happens under a lock.
# mkdir is the one atomic primitive every shell and both platforms share.
lock="$dir/.$sid.lock"
tries=0
until mkdir "$lock" 2>/dev/null; do
  tries=$((tries + 1))
  # A lock older than any hook could hold it is a crashed hook's; take it.
  if [ "$tries" -ge 40 ]; then
    rm -rf "$lock" 2>/dev/null
    mkdir "$lock" 2>/dev/null || exit 0
    break
  fi
  sleep 0.05
done
trap 'rmdir "$lock" 2>/dev/null' EXIT

current=""
seq=0
if [ -f "$dir/$sid.json" ]; then
  current=$(jq -r '.status // empty' "$dir/$sid.json" 2>/dev/null)
  seq=$(jq -r '.seq // 0' "$dir/$sid.json" 2>/dev/null)
  case "$seq" in '' | *[!0-9]*) seq=0 ;; esac
fi

# Precedence. Work resuming after a tool says "working" only over a state it
# can actually follow: waiting on the user (they answered), or working
# already. A late one must never reopen a turn that ended — that is the
# spinner that never stops.
case "$event" in
  PostToolUse | PostToolUseFailure | ElicitationResult)
    case "$current" in
      permission | question) ;;
      *) exit 0 ;;
    esac
    ;;
esac
seq=$((seq + 1))

pane="${TMUX_PANE:-}"
found=""
cwd=""
# A report between prompts reuses what the last full write found: walking the
# process tree on every tool call would cost a handful of `ps` runs each.
if [ -f "$dir/$sid.json" ]; then
  case "$event" in
    SessionStart | UserPromptSubmit) ;;
    *)
      found=$(jq -r '.pid // empty' "$dir/$sid.json" 2>/dev/null)
      pane=$(jq -r '.tmux_pane // empty' "$dir/$sid.json" 2>/dev/null)
      cwd=$(jq -r '.cwd // empty' "$dir/$sid.json" 2>/dev/null)
      ;;
  esac
fi
case "$found" in *[!0-9]*) found="" ;; esac

if [ -z "$found" ]; then
  pane="${TMUX_PANE:-}"
  # Walk up to the claude process this hook belongs to. The hook's own parent
  # is a shell claude spawned for the command, which dies the moment the hook
  # ends — recording *its* pid would make every heartbeat instantly stale.
  pid=$$
  i=0
  while [ "$i" -lt 6 ]; do
    pid=$(ps -o ppid= -p "$pid" 2>/dev/null | tr -d ' ')
    case "$pid" in '' | 0 | 1) break ;; esac
    # macOS ps prints comm as the executable's full path; Linux prints the
    # bare name. Compared by basename so both answer the same question.
    # The native installer names the binary after its version
    # (`~/.local/share/claude/versions/2.1.337`), so a bare version is
    # Claude too — and so is anything launched as `claude …`.
    comm=$(ps -o comm= -p "$pid" 2>/dev/null | tr -d ' ')
    comm=${comm##*/}
    arg0=$(ps -o args= -p "$pid" 2>/dev/null | awk '{print $1}')
    arg0=${arg0##*/}
    case "$comm" in
      claude* | node* | [0-9]*.[0-9]*.[0-9]*) found="$pid" ;;
    esac
    case "$arg0" in
      claude*) found="$pid" ;;
    esac
    [ -n "$found" ] && break
    i=$((i + 1))
  done
  # No claude in the ancestry: write nothing. A heartbeat that cannot be
  # validated later is a lie waiting to be believed.
  [ -n "$found" ] || exit 0
  cwd=$(printf '%s' "$input" | jq -r '.cwd // empty' 2>/dev/null)
fi

# Written whole then renamed, so forestui never reads half a file.
tmp="$dir/.$sid.$$.tmp"
printf '{"session_id":"%s","pid":%s,"tmux_pane":"%s","cwd":%s,"status":"%s","seq":%s}\n' \
  "$sid" "$found" "$pane" "$(printf '%s' "$cwd" | jq -R .)" "$status" "$seq" \
  > "$tmp" 2>/dev/null || { rm -f "$tmp" 2>/dev/null; exit 0; }
mv -f "$tmp" "$dir/$sid.json" 2>/dev/null || rm -f "$tmp" 2>/dev/null

# Heal the window stamp while we are here: whatever an earlier launch stamped
# on this window, the session running in this pane is *this* one — a manual
# `claude -r <other-id>` in a forestui window would otherwise wear the old
# session's badge until the window closed. Only on the events that walked the
# tree; the rest reuse a pane this already stamped.
case "$event" in
  SessionStart | UserPromptSubmit)
    if [ -n "${TMUX_PANE:-}" ]; then
      tmux set-option -w -t "$TMUX_PANE" @claude_session_id "$sid" 2>/dev/null || true
    fi
    ;;
esac
exit 0
