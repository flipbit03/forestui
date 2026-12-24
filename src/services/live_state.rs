//! What a session is doing, put together from its two witnesses.
//!
//! **The plugin's heartbeat** says *what* happened: a turn ended, a tool needs
//! approval, a subagent started. **Claude's own record**
//! (`<claude config>/sessions/<pid>.json`) says *whether* the session is still
//! busy. Neither is enough alone:
//!
//! - A turn ending is not a session going idle. Its subagents may still work,
//!   and a `/goal` or a blocking hook can send Claude straight back to work
//!   with no event at all. Claude's record stays `busy` through all of it.
//! - Hooks can be lost or late. An agent the user stops reports nothing.
//! - Claude's record is coarse: it never says what was asked, or that a turn
//!   failed. And its format is Claude's to change, so everything here still
//!   works, less exactly, without it.

use crate::agent_status::AgentState;

/// Claude's own word for a session, from its registry.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ClaudeStatus {
    /// Working, or something it started and waits for is: a turn, a
    /// subagent, a workflow, a goal being judged.
    Busy,
    /// Waiting for the user to answer something.
    Waiting,
    /// Showing a dialog the user opened (`/model`), or one of its own at
    /// startup. It asks nothing, and hides whether Claude is busy.
    Dialog,
    /// Idle, with a command still running in the background.
    Shell,
    Idle,
}

impl ClaudeStatus {
    /// `None` for a word this build does not know: no opinion, rather than
    /// a wrong one.
    /// `waiting_for` is Claude's note on a `waiting` status.
    pub fn parse(word: &str, waiting_for: &str) -> Option<Self> {
        match word {
            "busy" => Some(Self::Busy),
            "waiting" if waiting_for == "dialog open" => Some(Self::Dialog),
            "waiting" => Some(Self::Waiting),
            "shell" => Some(Self::Shell),
            "idle" => Some(Self::Idle),
            _ => None,
        }
    }
}

/// Something the user is being asked, as the plugin recorded it.
#[derive(Debug, Clone, Default, PartialEq, Eq, serde::Deserialize)]
#[serde(default)]
pub struct Ask {
    /// `permission` or `question`.
    pub kind: String,
    pub tool: String,
    /// The command, the file, the question. One line; may be empty.
    pub text: String,
    /// When it was asked, ms since the epoch.
    pub at: u64,
}

impl Ask {
    fn state(&self) -> AgentState {
        match self.kind.as_str() {
            "question" => AgentState::Question,
            _ => AgentState::Permission,
        }
    }

    /// The question as a sentence for the session's card.
    pub fn sentence(&self) -> Option<String> {
        let text = self.text.trim();
        match (self.kind.as_str(), self.tool.as_str()) {
            ("question", _) => (!text.is_empty()).then(|| format!("asks: {text}")),
            (_, "ExitPlanMode") => Some("wants you to approve its plan".into()),
            (_, "") => None,
            (_, "Bash") if !text.is_empty() => Some(format!("wants to run: {text}")),
            (_, tool) if text.is_empty() => Some(format!("wants to use {tool}")),
            (_, tool) => Some(format!("wants to use {tool}: {text}")),
        }
    }
}

/// One agent the plugin saw start and not stop yet.
#[derive(Debug, Clone, Default, PartialEq, Eq, serde::Deserialize)]
#[serde(default)]
pub struct Agent {
    pub id: String,
    #[serde(rename = "type")]
    pub kind: String,
}

/// What a heartbeat says beyond its status word.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Details {
    pub agents: Vec<Agent>,
    pub commands: usize,
    pub ask: Option<Ask>,
    /// Claude's word for why the last turn failed.
    pub error: String,
}

impl Details {
    /// How many agents run. A workflow stands for its agents: it counts
    /// itself only while none of them has been seen.
    fn agent_count(&self) -> usize {
        let workflows = self.agents.iter().filter(|a| a.kind == "workflow").count();
        match self.agents.len() - workflows {
            0 => workflows,
            agents => agents,
        }
    }
}

/// The heartbeat's side of the story.
#[derive(Debug, Clone, Copy)]
pub struct Reported<'a> {
    pub state: AgentState,
    /// When the heartbeat was written, ms since the epoch.
    pub at: u64,
    pub details: &'a Details,
}

/// What a session is doing, and what there is to say about it.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Activity {
    pub state: AgentState,
    /// Claude's own record vouches for `state`, so reading its screen could
    /// only make it worse.
    pub vouched: bool,
    /// `agents` rests on the plugin alone, which never hears of an agent the
    /// user stopped, while a dialog hides whether Claude is busy.
    pub unsure: bool,
    /// The agents the plugin has not seen stop, running or not.
    pub listed: Vec<String>,
    /// Agents running now.
    pub agents: usize,
    /// Commands left running in the background of a session that is
    /// otherwise free.
    pub commands: usize,
    /// What the user is being asked, while they are.
    pub ask: Option<String>,
    /// Why the last turn failed, in Claude's word; empty unless it did. Kept
    /// while the session idles, for a failure not looked at yet.
    pub error: String,
}

impl Activity {
    /// Opening a dialog changes nothing: a session that ran no agents before it,
    /// and has started none and reported nothing since, runs none now.
    pub fn settle(&mut self, before: &Self) {
        let started = self.listed.iter().any(|id| !before.listed.contains(id));
        if self.unsure && before.agents == 0 && !started {
            self.agents = 0;
            self.state = before.state;
        }
    }
}

/// Not working and not waiting for the user.
fn free(state: AgentState) -> bool {
    matches!(
        state,
        AgentState::Done | AgentState::Error | AgentState::Idle
    )
}

/// Put the two together. `claude` is its status and when it last changed.
pub fn combine(reported: Reported, claude: Option<(ClaudeStatus, u64)>) -> Activity {
    use AgentState::{Idle, Permission, Question, Working};
    let Reported { state, at, details } = reported;
    let asking = matches!(state, Permission | Question);
    let asked_at = details.ask.as_ref().map_or(at, |ask| ask.at);

    let unsure = matches!(claude, Some((ClaudeStatus::Dialog, _)))
        && free(state)
        && details.agent_count() > 0;
    let (state, vouched) = match claude {
        Some((ClaudeStatus::Waiting, _)) => {
            let asked = details.ask.as_ref().map(Ask::state);
            let fallback = if asking { state } else { Permission };
            (asked.unwrap_or(fallback), true)
        }
        // The last report stands. The dialog covers the screen, so that has
        // nothing to add.
        Some((ClaudeStatus::Dialog, _)) if unsure => (Working, true),
        Some((ClaudeStatus::Dialog, _)) => (state, true),
        // A question newer than Claude's word: it has not caught up yet.
        Some((_, since)) if asking && since <= asked_at => (state, false),
        Some((ClaudeStatus::Busy, _)) => (Working, true),
        // Free again, though nothing reported the answer or the end.
        Some((_, since)) if asking || (state == Working && since > at) => (Idle, true),
        // A prompt so fresh that Claude's word is still the old one.
        Some(_) if state == Working => (state, false),
        Some(_) => (state, true),
        // No word from Claude: agents still running keep the session working.
        None if free(state) && details.agent_count() > 0 => (Working, false),
        None => (state, false),
    };

    let quiet = matches!(claude, Some((ClaudeStatus::Idle | ClaudeStatus::Shell, _)));
    Activity {
        state,
        vouched,
        unsure,
        listed: details.agents.iter().map(|a| a.id.clone()).collect(),
        // A free session runs no agents, whatever a lost report left behind.
        agents: if quiet && vouched {
            0
        } else {
            details.agent_count()
        },
        commands: match claude {
            _ if !free(state) => 0,
            Some((ClaudeStatus::Shell, _)) => details.commands.max(1),
            Some((ClaudeStatus::Dialog, _)) | None => details.commands,
            Some(_) => 0,
        },
        ask: match state {
            Permission | Question => details.ask.as_ref().and_then(Ask::sentence),
            _ => None,
        },
        // Whatever came after it: the card keeps showing a failure nobody has
        // seen, and the script clears this when the next turn starts.
        error: details.error.clone(),
    }
}

/// Why a turn failed, in a few words for the card. An unknown word reads as
/// a plain error.
pub fn error_label(word: &str) -> &'static str {
    match word {
        "rate_limit" => "usage limit",
        "authentication_failed" => "signed out",
        "oauth_org_not_allowed" => "account not allowed",
        "account_on_hold" => "account on hold",
        "billing_error" => "billing problem",
        "invalid_request" => "invalid request",
        "model_not_found" => "model not available",
        "server_error" => "server error",
        "max_output_tokens" => "reply too long",
        "cloud_credential_error" => "cloud sign-in failed",
        _ => "error",
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use AgentState::{Done, Error, Idle, Permission, Question, Working};

    fn agents(kinds: &[&str]) -> Details {
        Details {
            agents: kinds
                .iter()
                .enumerate()
                .map(|(i, kind)| Agent {
                    id: format!("a{i}"),
                    kind: (*kind).into(),
                })
                .collect(),
            ..Details::default()
        }
    }

    fn asking(kind: &str, at: u64) -> Details {
        Details {
            ask: Some(Ask {
                kind: kind.into(),
                tool: "Bash".into(),
                text: "make test".into(),
                at,
            }),
            ..Details::default()
        }
    }

    fn at(state: AgentState, at: u64, details: &Details) -> Reported<'_> {
        Reported { state, at, details }
    }

    /// The whole point: the top agent's turn ended, its subagents have not.
    #[test]
    fn a_finished_turn_with_running_agents_is_working() {
        let two = agents(&["Explore", "general-purpose"]);
        let busy = combine(at(Done, 100, &two), Some((ClaudeStatus::Busy, 50)));
        assert_eq!((busy.state, busy.vouched, busy.agents), (Working, true, 2));
        // Without Claude's record the plugin's own list says so.
        let alone = combine(at(Done, 100, &two), None);
        assert_eq!(
            (alone.state, alone.vouched, alone.agents),
            (Working, false, 2)
        );
        // Claude is done: so is the session, and an agent whose end was
        // never reported does not keep it spinning, or counted.
        let over = combine(at(Done, 100, &two), Some((ClaudeStatus::Idle, 150)));
        assert_eq!((over.state, over.vouched, over.agents), (Done, true, 0));
    }

    /// A `/goal` being judged: the turn ended, nothing else runs, and Claude
    /// may go on by itself. No tick until it says it is idle.
    #[test]
    fn a_goal_being_judged_is_not_done() {
        let none = Details::default();
        let judging = combine(at(Done, 100, &none), Some((ClaudeStatus::Busy, 10)));
        assert_eq!(judging.state, Working);
        let failed = combine(at(Error, 100, &none), Some((ClaudeStatus::Busy, 10)));
        assert_eq!(failed.state, Working, "a retry is still work");
        assert_eq!(
            combine(at(Done, 100, &none), Some((ClaudeStatus::Idle, 101))).state,
            Done
        );
    }

    #[test]
    fn a_background_command_is_said_and_does_not_spin() {
        let one = Details {
            commands: 1,
            ..Details::default()
        };
        let shell = combine(at(Done, 100, &one), Some((ClaudeStatus::Shell, 110)));
        assert_eq!((shell.state, shell.commands), (Done, 1));
        // It ended without a word: Claude's record knows.
        let over = combine(at(Done, 100, &one), Some((ClaudeStatus::Idle, 200)));
        assert_eq!(over.commands, 0);
        // An older Claude: the plugin's count is all there is.
        assert_eq!(combine(at(Done, 100, &one), None).commands, 1);
        // While it works the count is stale, and not the news.
        assert_eq!(
            combine(at(Working, 100, &one), Some((ClaudeStatus::Busy, 90))).commands,
            0
        );
    }

    /// Waiting for the user wins, also when it is a subagent that asks and
    /// the turn has ended since.
    #[test]
    fn a_question_wins_over_running_agents() {
        let mut details = asking("permission", 100);
        details.agents = agents(&["general-purpose"]).agents;
        for reported in [Permission, Done, Working] {
            let waiting = combine(
                at(reported, 200, &details),
                Some((ClaudeStatus::Waiting, 120)),
            );
            assert_eq!(waiting.state, Permission, "{reported:?}");
            assert_eq!(waiting.ask.as_deref(), Some("wants to run: make test"));
            assert_eq!(waiting.agents, 1);
        }
        assert_eq!(
            combine(
                at(Done, 200, &asking("question", 100)),
                Some((ClaudeStatus::Waiting, 120))
            )
            .state,
            Question
        );
        // A dialog no hook reports (a sandbox's network request).
        let unreported = combine(
            at(Working, 200, &Details::default()),
            Some((ClaudeStatus::Waiting, 250)),
        );
        assert_eq!((unreported.state, unreported.ask), (Permission, None));
    }

    /// The moment it is answered, Claude's record says so; the hook for it
    /// comes only when the tool has finished, or never.
    #[test]
    fn an_answer_ends_the_question_at_once() {
        let details = asking("permission", 100);
        let state = |claude| combine(at(Permission, 105, &details), Some(claude));
        // Not caught up yet: still asking, and not vouched for.
        let fresh = state((ClaudeStatus::Busy, 50));
        assert_eq!((fresh.state, fresh.vouched), (Permission, false));
        assert_eq!(state((ClaudeStatus::Busy, 300)).state, Working);
        // Denied, and the turn is over.
        assert_eq!(state((ClaudeStatus::Idle, 300)).state, Idle);
        assert_eq!(state((ClaudeStatus::Idle, 300)).ask, None);
        // No record: the plugin's word stands, for the screen to correct.
        let alone = combine(at(Permission, 105, &details), None);
        assert_eq!((alone.state, alone.vouched), (Permission, false));
    }

    /// An Esc on a Claude that reports none: its record turns idle after the
    /// last report. One that is older than the report is only late.
    #[test]
    fn an_unreported_end_is_seen_in_claudes_record() {
        let none = Details::default();
        let ended = combine(at(Working, 100, &none), Some((ClaudeStatus::Idle, 200)));
        assert_eq!((ended.state, ended.vouched), (Idle, true));
        let late = combine(at(Working, 100, &none), Some((ClaudeStatus::Idle, 40)));
        assert_eq!((late.state, late.vouched), (Working, false));
    }

    /// `/model` is the user's own dialog, not a question for them.
    #[test]
    fn a_dialog_the_user_opened_asks_nothing() {
        let dialog = ClaudeStatus::parse("waiting", "dialog open").unwrap();
        let none = Details::default();
        for state in [Idle, Done, Working, Permission] {
            assert_eq!(
                combine(at(state, 100, &none), Some((dialog, 200))).state,
                state
            );
        }
        let one = agents(&["Explore"]);
        assert_eq!(
            combine(at(Done, 100, &one), Some((dialog, 200))).state,
            Working
        );
    }

    #[test]
    fn agents_are_counted_once() {
        assert_eq!(agents(&[]).agent_count(), 0);
        assert_eq!(agents(&["workflow"]).agent_count(), 1);
        assert_eq!(
            agents(&["workflow", "workflow-subagent", "workflow-subagent"]).agent_count(),
            2
        );
    }

    #[test]
    fn asks_read_as_sentences() {
        let ask = |kind: &str, tool: &str, text: &str| {
            Ask {
                kind: kind.into(),
                tool: tool.into(),
                text: text.into(),
                at: 0,
            }
            .sentence()
        };
        assert_eq!(
            ask("permission", "Bash", "cargo publish").as_deref(),
            Some("wants to run: cargo publish")
        );
        assert_eq!(
            ask("permission", "Edit", "src/main.rs").as_deref(),
            Some("wants to use Edit: src/main.rs")
        );
        assert_eq!(
            ask("permission", "mcp__x__y", "").as_deref(),
            Some("wants to use mcp__x__y")
        );
        assert_eq!(
            ask("permission", "ExitPlanMode", "").as_deref(),
            Some("wants you to approve its plan")
        );
        assert_eq!(
            ask("question", "AskUserQuestion", "Which one?").as_deref(),
            Some("asks: Which one?")
        );
        assert_eq!(ask("question", "", ""), None);
    }

    #[test]
    fn failures_have_a_reason() {
        assert_eq!(error_label("rate_limit"), "usage limit");
        assert_eq!(error_label("authentication_failed"), "signed out");
        assert_eq!(error_label(""), "error");
        assert_eq!(error_label("something_new"), "error");
        let details = Details {
            error: "rate_limit".into(),
            ..Details::default()
        };
        assert_eq!(
            combine(at(Error, 100, &details), Some((ClaudeStatus::Idle, 110))).error,
            "rate_limit"
        );
        // Idle since, with the failure perhaps not looked at yet.
        let idle = combine(at(Idle, 900, &details), Some((ClaudeStatus::Idle, 110)));
        assert_eq!((idle.state, idle.error.as_str()), (Idle, "rate_limit"));
    }

    /// An agent the user stopped is still in the plugin's list. `/model` must
    /// not bring it back to life.
    #[test]
    fn a_dialog_revives_no_stopped_agent() {
        let details = Details {
            agents: vec![Agent {
                id: "a1".into(),
                kind: "Explore".into(),
            }],
            ..Details::default()
        };
        let with = |status| combine(at(Done, 100, &details), Some((status, 110)));
        let (idle, busy) = (with(ClaudeStatus::Idle), with(ClaudeStatus::Busy));
        let settled = |before: &Activity| {
            let mut dialog = with(ClaudeStatus::Dialog);
            dialog.settle(before);
            (dialog.state, dialog.agents)
        };
        assert_eq!(settled(&idle), (Done, 0));
        assert_eq!(settled(&busy), (Working, 1), "one that runs still does");
        let before = combine(
            at(Done, 100, &Details::default()),
            Some((ClaudeStatus::Idle, 110)),
        );
        assert_eq!(settled(&before), (Working, 1), "started under the dialog");
    }

    #[test]
    fn an_unknown_word_is_no_opinion() {
        assert_eq!(ClaudeStatus::parse("busy", ""), Some(ClaudeStatus::Busy));
        assert_eq!(ClaudeStatus::parse("pondering", ""), None);
        for asks in ["", "permission prompt", "input needed"] {
            assert_eq!(
                ClaudeStatus::parse("waiting", asks),
                Some(ClaudeStatus::Waiting),
                "{asks}"
            );
        }
    }
}
