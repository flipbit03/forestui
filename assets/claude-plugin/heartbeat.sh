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
# id and its start time — the id found by walking up from this hook, which runs under a shell claude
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
    if [ "$(printf '%s' "$input" | jq -r '.tool_name // empty' 2>/dev/null)" = "AskUserQuestion" ]; then
      status=question
    else
      status=permission
    fi
    ;;
  Elicitation) status=question ;;
  Stop) status=done ;;
  StopFailure) status=error ;;
  *) exit 0 ;;
esac

mkdir -p "$dir" 2>/dev/null || exit 0

# Hooks of one session can overlap — a PostToolUse was seen running after the
# Stop of the same turn — so every read-decide-write happens under a lock.
# mkdir is the one atomic primitive every shell and both platforms share. The
# holder writes its pid inside, so a waiter can tell a lock that is merely
# busy (a slow `ps` walk on a loaded machine) from one a killed hook left
# behind: only a dead holder's lock is taken over. Giving up after ~5s loses
# this one report, which beats two writers racing.
lock="$dir/.$sid.lock"
release() {
  [ "$(cat "$lock/pid" 2>/dev/null)" = "$$" ] && rm -rf "$lock" 2>/dev/null
}
nap() { sleep 0.05 2>/dev/null || sleep 1; }
# Taking a dead lock over is a rename to a name only this waiter uses: of two
# waiters that both found the same dead holder, exactly one rename succeeds,
# so neither can delete the lock the other has just taken.
take_over() {
  mv "$lock" "$lock.dead.$$" 2>/dev/null && rm -rf "$lock.dead.$$" 2>/dev/null
}
tries=0
nopid=0
until mkdir "$lock" 2>/dev/null; do
  holder=$(cat "$lock/pid" 2>/dev/null)
  if [ -n "$holder" ]; then
    nopid=0
    if ! kill -0 "$holder" 2>/dev/null; then
      take_over
      continue
    fi
  else
    # A live holder writes its pid right after taking the lock. Still none
    # after ~1s: the holder died in between (killed, disk full).
    nopid=$((nopid + 1))
    if [ "$nopid" -ge 20 ]; then
      take_over
      nopid=0
      continue
    fi
  fi
  tries=$((tries + 1))
  [ "$tries" -ge 100 ] && exit 0
  nap
done
echo "$$" > "$lock/pid"
# dash runs no EXIT trap on a signal, and Claude kills a hook it gives up on.
trap release EXIT
trap 'release; exit 1' INT TERM HUP

current=""
seq=0
waiting=""
if [ -f "$dir/$sid.json" ]; then
  current=$(jq -r '.status // empty' "$dir/$sid.json" 2>/dev/null)
  seq=$(jq -r '.seq // 0' "$dir/$sid.json" 2>/dev/null)
  waiting=$(jq -r '.waiting_tool // empty' "$dir/$sid.json" 2>/dev/null)
  case "$seq" in '' | *[!0-9]*) seq=0 ;; esac
fi
tool=$(printf '%s' "$input" | jq -r '.tool_name // empty' 2>/dev/null)

# Precedence. Work resuming after a tool says "working" only over a state it
# can actually follow: waiting on the user (they answered). A late one must
# never reopen a turn that ended — that is the spinner that never stops — and
# a tool finishing *alongside* the one waiting for approval must not hide the
# wait: only the waiting tool's own result ends it. (PermissionRequest carries
# no tool_use_id to match on; the tool's name is the best key there is.)
case "$event" in
  PostToolUse | PostToolUseFailure)
    case "$current" in
      permission | question) ;;
      *) exit 0 ;;
    esac
    if [ -n "$waiting" ] && [ "$tool" != "$waiting" ]; then
      exit 0
    fi
    ;;
  ElicitationResult)
    [ "$current" = "question" ] || exit 0
    ;;
  # A compaction restarts the session's bookkeeping in the middle of a turn:
  # Claude is still working, so keep whatever it was doing.
  SessionStart)
    source=$(printf '%s' "$input" | jq -r '.source // empty' 2>/dev/null)
    if [ "$source" = "compact" ] && [ -n "$current" ]; then
      status="$current"
    fi
    ;;
esac
case "$event" in
  PermissionRequest) waiting="$tool" ;;
  *) [ "$status" = "permission" ] || [ "$status" = "question" ] || waiting="" ;;
esac
seq=$((seq + 1))

pane="${TMUX_PANE:-}"
found=""
cwd=""
started=""
# A report between prompts reuses what the last full write found: walking the
# process tree on every tool call would cost a handful of `ps` runs each.
if [ -f "$dir/$sid.json" ]; then
  case "$event" in
    SessionStart | UserPromptSubmit) ;;
    *)
      found=$(jq -r '.pid // empty' "$dir/$sid.json" 2>/dev/null)
      pane=$(jq -r '.tmux_pane // empty' "$dir/$sid.json" 2>/dev/null)
      cwd=$(jq -r '.cwd // empty' "$dir/$sid.json" 2>/dev/null)
      started=$(jq -r '.proc_start // empty' "$dir/$sid.json" 2>/dev/null)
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
  # When the claude process started, so forestui can tell it from a later
  # process that reuses its pid. Spelled exactly as forestui reads it back:
  # the start field of /proc/<pid>/stat (counted from the command name's last
  # `)`, which may itself hold spaces), else `ps -o lstart=` in UTC and the C
  # locale with its padding squeezed out.
  if [ -r "/proc/$found/stat" ]; then
    started=$(sed 's/.*) //' "/proc/$found/stat" 2>/dev/null | awk '{print $20}')
  else
    started=$(TZ=UTC LC_ALL=C ps -o lstart= -p "$found" 2>/dev/null | awk '{$1=$1; print}')
  fi
fi

# Written whole then renamed, so forestui never reads half a file. jq builds
# the JSON, so any cwd — empty, quoted, with a newline — stays valid.
tmp="$dir/.$sid.$$.tmp"
jq -n -c --arg sid "$sid" --argjson pid "$found" --arg pane "$pane" --arg cwd "$cwd" \
  --arg status "$status" --argjson seq "$seq" --arg waiting "$waiting" \
  --arg started "$started" \
  '{session_id: $sid, pid: $pid, tmux_pane: $pane, cwd: $cwd, status: $status,
    seq: $seq, waiting_tool: $waiting, proc_start: $started}' \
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
