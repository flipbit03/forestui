#!/bin/sh
# Record where a Claude session is running, so forestui can see sessions it
# did not start — a `claude -r <id>` typed into a hand-made tmux window, or a
# terminal with no tmux at all. The window-option stamp only covers windows
# forestui opened; this hook runs inside *every* session on the machine, which
# is the one vantage point that sees them all.
#
# Installed, updated and removed by forestui, which puts its own copy back over
# any change made here. For hooks of your own, write your own plugin.
#
# One file per session under ~/.config/forestui/live/, written on SessionStart
# (or the first event after it, for a plugin installed mid-session), refreshed
# by every event below and removed on SessionEnd.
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

# What Claude asks for can hold a secret: these files are the user's alone.
umask 077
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

# What this session's file said before, and what it says after this event. All
# of it is decided in one jq program: read once, written once.
#
# `status` is one word for the session, `seq` counts the reports that changed
# it. Next to them, details forestui shows or checks against Claude's own
# busy/idle record:
#
#   agents   the subagents, workflows and teammates running now; `background`
#            marks those known to go on without the turn that started them
#   shells   commands left running in the background, as of the last Stop
#   ask      what the user is being asked, by whom (`agent`, empty for the
#            main conversation), since when, and the status to go back to
#   error    why the last turn failed, in Claude's word
old='{}'
if [ -f "$dir/$sid.json" ]; then
  old=$(jq -c 'if type == "object" then . else {} end' "$dir/$sid.json" 2>/dev/null)
  [ -n "$old" ] || old='{}'
fi
next=$(printf '%s' "$input" | jq -c --arg event "$event" --argjson old "$old" '
  . as $in
  | ($in.agent_id // "") as $agent
  | ($in.tool_name // "") as $tool
  | ($old + {
      status: ($old.status // ""), seq: ($old.seq // 0),
      agents: ($old.agents // []), shells: ($old.shells // 0),
      ask: ($old.ask // null), error: ($old.error // "")
    } | del(.waiting_tool)) as $was

  # One line of text, short enough for a card. Cut before it is cleaned too:
  # a long script would keep gsub busy for seconds.
  | def line: tostring | .[0:1000] | gsub("[[:cntrl:][:space:]]+"; " ") | .[0:200];
    def report(word): .status = word | .seq += 1;
    def waits: .status == "permission" or .status == "question";
    # The main conversation moved on, so nothing it asked is still open. A
    # subagent keeps waiting for its own answer.
    def main_moved_on(word):
      if .ask != null and (.ask.agent // "") != "" and waits
      then .ask.was = word | .seq += 1
      else .ask = null | report(word) end;
    def asks(word):
      ($in.tool_input // {}) as $i
      | (if waits then (.ask.was // "working")
         elif $agent == "" then "working" else .status end) as $before
      | .ask = {
          kind: word, tool: $tool, agent: $agent, was: $before,
          at: (now * 1000 | floor),
          text: ((if ($i | type) == "object" then
                    ($i.questions[0]?.question // $i.command // $i.file_path // $i.path
                     // $i.notebook_path // $i.url // $i.pattern // $i.query
                     // $i.skill // $i.description)
                  else null end) // $in.message // "" | line)
        }
      | report(word);
    # An agent that is gone is not waiting for an answer.
    def drop_orphan_ask:
      (.ask.agent // "") as $asker
      | if $asker == "" or any(.agents[]; .id == $asker) then .
        else .ask.was as $before | .ask = null
          | if waits then report($before // "working") else . end end;
    def teammate: .type as $type | .id | startswith("a" + $type + "-");
    # Everything Claude lists as running is running. Two kinds are not in
    # that list under the id they start and stop with: a teammate, which is
    # listed even while it idles, and the agents of a workflow.
    def in_flight:
      ($in.background_tasks // null) as $list
      | if ($list | type) != "array" then . else
          [$list[] | select(.type == "subagent" or .type == "workflow")
            | {id: .id, type: (if .type == "workflow" then "workflow" else (.agent_type // "") end), background: true}] as $listed
          | ([$list[].type]) as $types
          | .agents = ($listed + [.agents[]
              | . as $a
              | select(($listed | map(.id) | index($a.id)) == null)
              | select((($types | index("workflow")) != null and $a.type == "workflow-subagent")
                    or (($types | index("teammate")) != null and ($a | teammate)))])
          | .shells = ([$types[] | select(. == "shell" or . == "monitor")] | length)
          | drop_orphan_ask
        end;

  $was
  | if $event == "SessionStart" then
      # A compaction restarts the session in the middle of a turn: Claude is
      # still doing whatever it was doing.
      if $in.source == "compact" and .status != "" then .seq += 1
      else .agents = [] | .shells = 0 | .ask = null | .error = "" | report("idle") end
    elif $event == "UserPromptSubmit" then
      .error = "" | main_moved_on("working")
    elif $event == "PermissionRequest" then
      # A question comes through the same event, told apart by its tool.
      asks(if $tool == "AskUserQuestion" then "question" else "permission" end)
    elif $event == "Elicitation" then asks("question")
    elif $event == "PostToolUse" or $event == "PostToolUseFailure" then
      # Only the tool that was waiting ends the wait, and only the agent that
      # asked for it: another one finishing alongside must not hide the
      # question, and a late result must never reopen a turn that ended.
      ($in.tool_response | if type == "object" and .status != "completed" then .agentId else null end) as $launched
      | if waits and $tool == (.ask.tool // $tool) and $agent == (.ask.agent // "")
        then (.ask.was // "working") as $before | .ask = null | report($before)
        elif $launched != null and any(.agents[]; .id == $launched)
        then .agents |= map(if .id == $launched then .background = true else . end)
        else empty end
    elif $event == "ElicitationResult" then
      if .status == "question" then (.ask.was // "working") as $before | .ask = null | report($before)
      else empty end
    elif $event == "SubagentStart" then
      # The internal helpers Claude runs for itself have no type.
      if $agent == "" or ($in.agent_type // "") == "" then empty
      else .agents = ([.agents[] | select(.id != $agent)] + [{id: $agent, type: $in.agent_type}]) end
    elif $event == "SubagentStop" then
      # The list this event carries still holds the agent that is stopping.
      if any(.agents[]; .id == $agent) then .agents = [.agents[] | select(.id != $agent)] | drop_orphan_ask
      else empty end
    elif $event == "Notification" then
      # Idle at the prompt: Claude sends this only with no agent running.
      .agents = [] | .ask = null | report("idle")
    elif $event == "Stop" then in_flight | main_moved_on("done")
    elif $event == "StopFailure" then
      .error = ($in.error // "" | line) | main_moved_on("error")
    elif $event == "Interrupt" then
      # Esc ends the agents the turn was waiting for, and nothing reports that.
      .agents |= map(select(.background or teammate or (.type | startswith("workflow"))))
      | drop_orphan_ask | main_moved_on("idle")
    else empty end
' 2>/dev/null)
[ -n "$next" ] || exit 0

pane="${TMUX_PANE:-}"
found=""
cwd=""
started=""
# A report between prompts reuses what the last full write found: walking the
# process tree on every tool call would cost a handful of `ps` runs each.
case "$event" in
  SessionStart | UserPromptSubmit) ;;
  *)
    found=$(printf '%s' "$old" | jq -r '.pid // empty' 2>/dev/null)
    ;;
esac
case "$found" in *[!0-9]*) found="" ;; esac

if [ -n "$found" ]; then
  place='{}'
else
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
  place=$(jq -n -c --argjson pid "$found" --arg pane "$pane" --arg cwd "$cwd" --arg started "$started" \
    '{pid: $pid, tmux_pane: $pane, cwd: $cwd, proc_start: $started}' 2>/dev/null) || exit 0
fi

# Written whole then renamed, so forestui never reads half a file. jq builds
# the JSON, so any text — empty, quoted, with a newline — stays valid.
tmp="$dir/.$sid.$$.tmp"
printf '%s' "$next" | jq -c --arg sid "$sid" --argjson place "$place" \
  '. + {session_id: $sid} + $place' \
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
