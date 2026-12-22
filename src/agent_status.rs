//! What each Claude session is doing, and what that looks like.
//!
//! The plugin reports one word per session — the *state* — from Claude's own
//! hooks into the session's heartbeat file. Everything else is decided here,
//! in one place: which states deserve an icon, which icon, how the spinner
//! turns, and when a finished session stops asking to be looked at. Both the
//! tmux tabs and forestui's own panes draw from [`Tracker::indicator`], so the
//! two can never disagree.

use std::collections::HashMap;

/// A session's state as the plugin last reported it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum AgentState {
    /// At the prompt, or no report yet.
    #[default]
    Idle,
    /// Thinking or running tools.
    Working,
    /// Waiting for the user to approve a tool.
    Permission,
    /// Waiting for the user to answer a question.
    Question,
    /// Finished a turn.
    Done,
    /// The turn ended on an API error.
    Error,
}

impl AgentState {
    /// The plugin's word for a state. Anything unknown — an empty field from a
    /// plugin too old to report, or a word a newer one added — reads as idle:
    /// no icon is the honest answer to a report we cannot interpret.
    pub fn parse(word: &str) -> Self {
        match word {
            "working" => Self::Working,
            "permission" => Self::Permission,
            "question" => Self::Question,
            "done" => Self::Done,
            "error" => Self::Error,
            _ => Self::Idle,
        }
    }
}

/// What a session shows, when it shows anything.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Indicator {
    Working,
    Permission,
    Question,
    /// Finished, and nobody has looked at it since.
    Done,
    /// Failed, and nobody has looked at it since.
    Error,
}

impl Indicator {
    /// The glyph, with the spinner's current frame for `Working`. Every glyph
    /// is one cell wide in any monospace font — no emoji, no Nerd Font — so a
    /// tmux status bar and the terminal drawing it agree on where text goes.
    pub fn glyph(self, spinner: &Spinner, frame: usize) -> &'static str {
        match self {
            Self::Working => spinner.frames[frame % spinner.frames.len()],
            Self::Permission => "!",
            Self::Question => "?",
            Self::Done => "✓",
            Self::Error => "✗",
        }
    }

    /// A few words for places with room to say what the glyph means.
    pub fn label(self) -> &'static str {
        match self {
            Self::Working => "working",
            Self::Permission => "needs permission",
            Self::Question => "has a question",
            Self::Done => "done",
            Self::Error => "error",
        }
    }

    /// Which of several indicators a summary shows — a worktree with one
    /// session waiting on the user and another working says "waiting".
    pub fn urgency(self) -> u8 {
        match self {
            Self::Permission | Self::Question => 4,
            Self::Error => 3,
            Self::Done => 2,
            Self::Working => 1,
        }
    }

    /// The most urgent of a set, if any. Only for places that show one
    /// session's worth of state (a tmux tab); a summary over several sessions
    /// rotates instead — see [`Indicator::rotation`].
    pub fn most_urgent(all: impl IntoIterator<Item = Self>) -> Option<Self> {
        all.into_iter().max_by_key(|indicator| indicator.urgency())
    }

    /// Where an indicator sits in a rotation. Unlike [`Indicator::urgency`]
    /// this is a total order, so a rotation reads the same every cycle.
    fn rotation_rank(self) -> u8 {
        match self {
            Self::Permission => 0,
            Self::Question => 1,
            Self::Error => 2,
            Self::Done => 3,
            Self::Working => 4,
        }
    }

    /// The distinct indicators of a set, in rotation order: `!` `?` `✗` `✓`
    /// and the spinner last. A summary shows them one after another rather
    /// than the most urgent alone, which hid every working agent behind a
    /// single finished one.
    pub fn rotation(all: impl IntoIterator<Item = Self>) -> Vec<Self> {
        let mut distinct: Vec<Self> = Vec::new();
        for indicator in all {
            if !distinct.contains(&indicator) {
                distinct.push(indicator);
            }
        }
        distinct.sort_by_key(|indicator| indicator.rotation_rank());
        distinct
    }
}

/// How long a rotating summary shows each of its indicators.
pub const ROTATION_MS: u64 = 1000;

/// The rotation slot for a moment in time. Wall-clock derived like
/// [`frame_at`], so every summary — the outer title, each sidebar row, the
/// tab's progress ring — is on the same indicator at the same moment.
pub fn rotation_slot(epoch_ms: u128) -> usize {
    frame_at(epoch_ms, ROTATION_MS)
}

/// The indicator a rotation shows in `slot`.
pub fn shown(rotation: &[Indicator], slot: usize) -> Option<Indicator> {
    (!rotation.is_empty()).then(|| rotation[slot % rotation.len()])
}

/// What the outer terminal's progress ring shows in `slot`. The ring only
/// tells what is *in progress*: a `✓` never reaches it. During a slot where
/// the summary shows `✓`, the ring holds the in-progress indicator of the
/// nearest earlier slot, so it follows the title without blinking off — `✓`
/// alongside a working agent is a steady spin, and `✓` alone is no ring.
pub fn ring_shown(rotation: &[Indicator], slot: usize) -> Option<Indicator> {
    let len = rotation.len();
    (0..len)
        .map(|back| rotation[(slot % len + len - back) % len])
        .find(|indicator| *indicator != Indicator::Done)
}

/// One spinner style for the working state.
#[derive(Debug, PartialEq, Eq)]
pub struct Spinner {
    pub slug: &'static str,
    pub name: &'static str,
    pub frames: &'static [&'static str],
}

/// The styles Settings offers. All single-width, none from a Nerd Font.
pub const SPINNERS: &[Spinner] = &[
    Spinner {
        slug: "half-circle",
        name: "Half circle",
        frames: &["◐", "◓", "◑", "◒"],
    },
    Spinner {
        slug: "quarter-circle",
        name: "Quarter circle",
        frames: &["◴", "◷", "◶", "◵"],
    },
    Spinner {
        slug: "braille",
        name: "Braille",
        frames: &["⠋", "⠙", "⠹", "⠸", "⠼", "⠴", "⠦", "⠧", "⠇", "⠏"],
    },
    Spinner {
        slug: "dots",
        name: "Dots",
        frames: &["⣾", "⣽", "⣻", "⢿", "⡿", "⣟", "⣯", "⣷"],
    },
    Spinner {
        slug: "line",
        name: "Line",
        frames: &["|", "/", "-", "\\"],
    },
    Spinner {
        slug: "pulse",
        name: "Pulse",
        frames: &["·", "•", "●", "•"],
    },
    Spinner {
        slug: "arrows",
        name: "Arrows",
        frames: &["←", "↖", "↑", "↗", "→", "↘", "↓", "↙"],
    },
    Spinner {
        slug: "static",
        name: "Static dot",
        frames: &["●"],
    },
];

/// How long each spinner frame stays up, as Settings offers it.
pub const SPEEDS_MS: &[u64] = &[100, 200, 300, 500, 1000, 1500];

pub const DEFAULT_SPINNER: &str = "half-circle";
pub const DEFAULT_SPEED_MS: u64 = 500;

/// A spinner by its settings slug; unknown slugs get the default, so a stale
/// or hand-edited settings file never blocks anything.
pub fn spinner(slug: &str) -> &'static Spinner {
    SPINNERS
        .iter()
        .find(|s| s.slug == slug)
        .unwrap_or(&SPINNERS[0])
}

/// A speed the picker offers, nearest to whatever the settings file holds.
pub fn speed(ms: u64) -> u64 {
    SPEEDS_MS
        .iter()
        .copied()
        .min_by_key(|candidate| candidate.abs_diff(ms))
        .unwrap_or(DEFAULT_SPEED_MS)
}

/// The spinner frame for a moment in time. Derived from the wall clock rather
/// than counted, so every place that draws a spinner — each tmux tab and every
/// pane in forestui — shows the same frame without coordinating.
pub fn frame_at(epoch_ms: u128, interval_ms: u64) -> usize {
    (epoch_ms / u128::from(interval_ms.max(1))) as usize
}

/// Remembers what each session was doing, so a *change* can be told apart
/// from a repeat, and which finished sessions are still waiting to be seen.
#[derive(Debug, Default)]
pub struct Tracker {
    /// The plugin's last report per session: the word and its counter.
    reported: HashMap<String, (AgentState, u64)>,
    /// What the session is taken to be doing: the report, unless the screen
    /// check corrected it since (an Esc, an answered prompt). A correction
    /// holds until the plugin reports something new.
    effective: HashMap<String, AgentState>,
    /// Sessions that finished (or failed) while nobody was looking. Kept
    /// apart from the state because the plugin moves on — an idle notice a
    /// minute later says "idle", and the tick must still be there.
    unseen: HashMap<String, Indicator>,
    /// Consecutive screen checks that found no spinner line on a session
    /// taken to be working.
    misses: HashMap<String, u8>,
    /// Consecutive screen checks that found the spinner line on a session
    /// taken to be finished.
    resumes: HashMap<String, u8>,
}

/// Screen checks in a row without a spinner line before "working" is
/// believed to be over. One miss can be a frame caught mid-redraw.
const MISSES_TO_IDLE: u8 = 2;
/// Screen checks in a row *with* the spinner line before a finished session
/// is believed to be working again.
const RESUMES_TO_WORKING: u8 = 2;

impl Tracker {
    /// Fold one report. `seq` is the plugin's counter: a report already
    /// folded is no news, and a new report — even of the same word — replaces
    /// any screen correction. `viewed` says whether the session's window is on
    /// someone's screen right now: a turn that finishes in front of the user
    /// was seen finishing, and earns no tick.
    ///
    /// Returns whether the session's indicator changed.
    pub fn observe(&mut self, session_id: &str, state: AgentState, seq: u64, viewed: bool) -> bool {
        let before = self.indicator(session_id);
        let previous = self.reported.insert(session_id.to_string(), (state, seq));
        if previous == Some((state, seq)) {
            return false;
        }
        let first_sight = previous.is_none();
        let was = self.effective.insert(session_id.to_string(), state);
        self.misses.remove(session_id);
        self.resumes.remove(session_id);
        match state {
            AgentState::Working | AgentState::Permission | AgentState::Question => {
                self.unseen.remove(session_id);
            }
            // Only a *transition* raises the flag. A session already done
            // when first seen — forestui just started — has no news to tell:
            // it may well have been read an hour ago (and if it was not, the
            // flag persisted in tmux comes back through `seed_unseen`).
            AgentState::Done | AgentState::Error
                if !first_sight && was != Some(state) && !viewed =>
            {
                let flag = if state == AgentState::Done {
                    Indicator::Done
                } else {
                    Indicator::Error
                };
                self.unseen.insert(session_id.to_string(), flag);
            }
            _ => {}
        }
        before != self.indicator(session_id)
    }

    /// Fold a screen check. Hooks cannot see an Esc (no hook fires), an
    /// approval or an answer (nothing fires until the tool finishes), or a
    /// denial (nothing fires at all); the screen can. `changed` says whether
    /// the pane's content moved since the previous check: Claude hides its
    /// spinner line while streaming text, so a pane that is still being
    /// written to counts as working too. Returns whether the indicator
    /// changed.
    ///
    /// `settled` says the last report is old enough to trust a finished
    /// session's screen against it: Claude fires `Stop` *before* it redraws,
    /// so for a moment the spinner line is still up under a fresh "done" —
    /// believing it would wipe the tick of a turn that did finish.
    pub fn screen(
        &mut self,
        session_id: &str,
        screen: Screen,
        changed: bool,
        settled: bool,
    ) -> bool {
        let before = self.indicator(session_id);
        let state = self.effective.get(session_id).copied();
        match (state, screen) {
            (Some(AgentState::Working), Screen::Working) => {
                self.misses.remove(session_id);
            }
            (Some(AgentState::Working), _) if changed => {
                self.misses.remove(session_id);
            }
            // Working, but no spinner and nothing moving: an Esc ended it.
            (Some(AgentState::Working), Screen::Prompt | Screen::Other)
            // Waiting, but the prompt is back: denied or cancelled.
            | (Some(AgentState::Permission | AgentState::Question), Screen::Prompt) => {
                let misses = self.misses.entry(session_id.to_string()).or_default();
                *misses += 1;
                if *misses >= MISSES_TO_IDLE {
                    self.misses.remove(session_id);
                    self.effective.insert(session_id.to_string(), AgentState::Idle);
                }
            }
            // Waiting, and the spinner is back: approved or answered.
            (Some(AgentState::Permission | AgentState::Question), Screen::Working) => {
                self.misses.remove(session_id);
                self.effective.insert(session_id.to_string(), AgentState::Working);
            }
            // Reported finished, but Claude's own spinner line is up: work
            // resumed without a hook — a compaction resets the report to
            // idle mid-turn, a blocking Stop hook sends Claude back to work.
            // Only the spinner line counts here, never a merely changing
            // pane: a finished turn's last lines are still being drawn.
            (Some(AgentState::Idle | AgentState::Done | AgentState::Error), Screen::Working)
                if settled =>
            {
                let resumes = self.resumes.entry(session_id.to_string()).or_default();
                *resumes += 1;
                if *resumes >= RESUMES_TO_WORKING {
                    self.resumes.remove(session_id);
                    self.misses.remove(session_id);
                    self.unseen.remove(session_id);
                    self.effective.insert(session_id.to_string(), AgentState::Working);
                }
            }
            (Some(AgentState::Idle | AgentState::Done | AgentState::Error), _) => {
                self.resumes.remove(session_id);
            }
            _ => {}
        }
        before != self.indicator(session_id)
    }

    /// The last report folded for a session: its word and counter.
    pub fn reported(&self, session_id: &str) -> Option<(AgentState, u64)> {
        self.reported.get(session_id).copied()
    }

    /// The user is looking at this session's window now. Returns whether that
    /// cleared anything.
    pub fn seen(&mut self, session_id: &str) -> bool {
        self.unseen.remove(session_id).is_some()
    }

    /// Restore an unseen flag kept across a restart.
    pub fn seed_unseen(&mut self, session_id: &str, flag: Indicator) {
        if matches!(flag, Indicator::Done | Indicator::Error) {
            self.unseen.insert(session_id.to_string(), flag);
        }
    }

    /// The session's unseen flag, if it has one.
    pub fn unseen(&self, session_id: &str) -> Option<Indicator> {
        self.unseen.get(session_id).copied()
    }

    /// Forget sessions that are no longer running.
    pub fn retain(&mut self, alive: impl Fn(&str) -> bool) {
        self.reported.retain(|id, _| alive(id));
        self.effective.retain(|id, _| alive(id));
        self.unseen.retain(|id, _| alive(id));
        self.misses.retain(|id, _| alive(id));
        self.resumes.retain(|id, _| alive(id));
    }

    /// What a session shows right now.
    pub fn indicator(&self, session_id: &str) -> Option<Indicator> {
        match self.effective.get(session_id) {
            Some(AgentState::Working) => Some(Indicator::Working),
            Some(AgentState::Permission) => Some(Indicator::Permission),
            Some(AgentState::Question) => Some(Indicator::Question),
            _ => self.unseen.get(session_id).copied(),
        }
    }

    /// Whether the session is taken to be working or waiting on the user —
    /// the states a screen check can correct.
    pub fn active(&self, session_id: &str) -> bool {
        matches!(
            self.effective.get(session_id),
            Some(AgentState::Working | AgentState::Permission | AgentState::Question)
        )
    }

    /// Whether anything could need a "seen" decision soon: a session working
    /// or waiting (it may finish), or one already flagged.
    pub fn watching(&self) -> bool {
        !self.unseen.is_empty()
            || self.effective.values().any(|state| {
                matches!(
                    state,
                    AgentState::Working | AgentState::Permission | AgentState::Question
                )
            })
    }
}

/// What a Claude pane shows, as far as the status cares.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Screen {
    /// The spinner line — `✽ Embellishing… (5s · ↓ 114 tokens)` — which
    /// Claude draws exactly while it works: thinking, streaming, running a
    /// tool.
    Working,
    /// The input box, ready for a prompt, and no spinner: nothing is
    /// happening and nothing is being asked.
    Prompt,
    /// Anything else — a permission or question dialog in place of the
    /// input box.
    Other,
}

/// Read a pane's text. `None` when the screen does not look like Claude's
/// at all (no input box or dialog rules), which must change nothing.
///
/// Claude's input box is two full-width `─` rules with the `❯` prompt on the
/// line right after the first. The spinner line is the last line that starts
/// in column 0 above the box: what sits between them is indented (the
/// `⎿ Tip:` line, a to-do list's items, a queued message) or blank. Only
/// that one line is looked at, so a quote of an old spinner line in a turn's
/// output can never be mistaken for a live one. A dialog replaces the box:
/// its first line after the rule is the dialog's title, not `❯`.
pub fn classify(pane_text: &str) -> Option<Screen> {
    let lines: Vec<&str> = pane_text.lines().collect();
    let top = input_box_top(&lines)?;
    let above = lines[..top]
        .iter()
        .rev()
        .take(SPINNER_SEARCH)
        .find(|line| !line.trim().is_empty() && !line.starts_with(char::is_whitespace));
    if above.is_some_and(|line| is_spinner_line(line) || is_agents_line(line)) {
        return Some(Screen::Working);
    }
    let prompt = lines
        .get(top + 1)
        .is_some_and(|line| line.trim_start().starts_with('❯'));
    Some(if prompt {
        Screen::Prompt
    } else {
        Screen::Other
    })
}

/// How far above the input box the spinner line is looked for — a to-do
/// list can stand between the two.
const SPINNER_SEARCH: usize = 16;

/// The text above Claude's input box (or dialog), when the pane has one.
pub fn above_input_box(pane_text: &str) -> Option<&str> {
    let lines: Vec<&str> = pane_text.lines().collect();
    let top = input_box_top(&lines)?;
    let end: usize = lines[..top].iter().map(|line| line.len() + 1).sum();
    pane_text.get(..end.min(pane_text.len()))
}

/// The index of the input box's (or dialog's) top rule: the second-to-last
/// full-width rule on the screen.
fn input_box_top(lines: &[&str]) -> Option<usize> {
    let rules: Vec<usize> = lines
        .iter()
        .enumerate()
        .filter(|(_, line)| is_rule(line))
        .map(|(index, _)| index)
        .collect();
    (rules.len() >= 2).then(|| rules[rules.len() - 2])
}

/// A horizontal rule: a line that starts with a run of `─` and is mostly
/// rule. Claude's input box puts the session name into its top rule
/// (`──── yolo:forestui ─`), so a few other characters are allowed.
fn is_rule(line: &str) -> bool {
    let trimmed = line.trim();
    if !trimmed.starts_with("───") {
        return false;
    }
    let total = trimmed.chars().count();
    let rule = trimmed.chars().filter(|c| *c == '─').count();
    rule * 2 >= total
}

/// The glyphs Claude cycles its spinner through. `●` (a message) and `⎿`
/// (a result) are deliberately not among them.
const SPINNER_GLYPHS: &[char] = &['·', '✢', '✳', '✶', '✻', '✽', '*'];

/// `<glyph> <text>… (<n>s …` — one of Claude's spinner glyphs, a space, text
/// ending in `…` (a verb, or the current to-do's own words), then either the
/// end of the line or the elapsed-time parenthesis.
fn is_spinner_line(line: &str) -> bool {
    let mut chars = line.chars();
    let Some(glyph) = chars.next() else {
        return false;
    };
    if !SPINNER_GLYPHS.contains(&glyph) || chars.next() != Some(' ') {
        return false;
    }
    let rest = chars.as_str();
    let Some((text, after)) = rest.split_once('…') else {
        return false;
    };
    if text.trim().is_empty() {
        return false;
    }
    let after = after.trim_end();
    after.is_empty()
        || after
            .strip_prefix(" (")
            .and_then(|tail| tail.chars().next())
            .is_some_and(|c| c.is_ascii_digit())
}

/// `✻ Waiting for 2 background agents to finish` — what Claude leaves in the
/// spinner line's place when its turn is over and its agents still work.
fn is_agents_line(line: &str) -> bool {
    line.strip_prefix(SPINNER_GLYPHS)
        .and_then(|rest| rest.strip_prefix(" Waiting for "))
        .is_some_and(|rest| {
            rest.starts_with(|c: char| c.is_ascii_digit()) && rest.trim_end().ends_with("to finish")
        })
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A turn that is over while its agents work: Claude says so where the
    /// spinner was. Older ones of those lines, further up, mean nothing.
    #[test]
    fn waiting_for_agents_reads_as_working() {
        let screen = |above: &str| {
            let rule = "─".repeat(80);
            format!("● STARTED\n\n{above}\n\n{rule}\n❯ \n{rule}\n  ? for shortcuts\n")
        };
        for line in [
            "✻ Waiting for 1 background agent to finish",
            "✻ Waiting for 12 background agents to finish",
            "✻ Waiting for 1 dynamic workflow to finish",
        ] {
            assert_eq!(classify(&screen(line)), Some(Screen::Working), "{line}");
        }
        assert_eq!(
            classify(&screen(
                "✻ Waiting for 1 background agent to finish\n\n● All done."
            )),
            Some(Screen::Prompt)
        );
        assert_eq!(
            classify(&screen("✻ Waiting for you to finish")),
            Some(Screen::Prompt)
        );
    }

    /// The plugin's words, and the fallback for words it does not know yet.
    #[test]
    fn states_parse_from_the_plugin_words() {
        assert_eq!(AgentState::parse("working"), AgentState::Working);
        assert_eq!(AgentState::parse("permission"), AgentState::Permission);
        assert_eq!(AgentState::parse("question"), AgentState::Question);
        assert_eq!(AgentState::parse("done"), AgentState::Done);
        assert_eq!(AgentState::parse("error"), AgentState::Error);
        assert_eq!(AgentState::parse("idle"), AgentState::Idle);
        assert_eq!(AgentState::parse(""), AgentState::Idle);
        assert_eq!(AgentState::parse("from-the-future"), AgentState::Idle);
    }

    /// The whole lifecycle of a turn the user was not watching: spinner,
    /// waiting, spinner, tick — and the tick outlives the idle notice that
    /// follows a minute later, until the window is looked at.
    #[test]
    fn a_turn_finished_out_of_sight_leaves_a_tick_until_seen() {
        let mut t = Tracker::default();
        t.observe("s", AgentState::Idle, 1, false);
        assert_eq!(t.indicator("s"), None);

        assert!(t.observe("s", AgentState::Working, 2, false));
        assert_eq!(t.indicator("s"), Some(Indicator::Working));

        assert!(t.observe("s", AgentState::Permission, 3, false));
        assert_eq!(t.indicator("s"), Some(Indicator::Permission));

        t.observe("s", AgentState::Working, 4, false);
        assert!(t.observe("s", AgentState::Done, 5, false));
        assert_eq!(t.indicator("s"), Some(Indicator::Done));

        // Claude's idle notice arrives later; the tick stays.
        assert!(!t.observe("s", AgentState::Idle, 6, false));
        assert_eq!(t.indicator("s"), Some(Indicator::Done));

        assert!(t.seen("s"));
        assert_eq!(t.indicator("s"), None);
        assert!(!t.seen("s"), "nothing left to clear");
    }

    /// A turn that finishes on screen was seen finishing.
    #[test]
    fn a_turn_finished_in_view_leaves_nothing() {
        let mut t = Tracker::default();
        t.observe("s", AgentState::Working, 7, true);
        t.observe("s", AgentState::Done, 8, true);
        assert_eq!(t.indicator("s"), None);
    }

    /// Errors flag like completions, with their own glyph.
    #[test]
    fn an_error_out_of_sight_is_flagged() {
        let mut t = Tracker::default();
        t.observe("s", AgentState::Working, 9, false);
        t.observe("s", AgentState::Error, 10, false);
        assert_eq!(t.indicator("s"), Some(Indicator::Error));
        // A new prompt clears it: the user is clearly back.
        t.observe("s", AgentState::Working, 11, false);
        assert_eq!(t.indicator("s"), Some(Indicator::Working));
        t.observe("s", AgentState::Done, 12, true);
        assert_eq!(t.indicator("s"), None);
    }

    /// A restart must not light up every session that ever finished.
    #[test]
    fn a_session_already_done_when_first_seen_is_quiet() {
        let mut t = Tracker::default();
        t.observe("s", AgentState::Done, 13, false);
        assert_eq!(t.indicator("s"), None);
        // And a repeat of the same report is not a transition either.
        t.observe("s", AgentState::Done, 14, false);
        assert_eq!(t.indicator("s"), None);
    }

    #[test]
    fn retain_forgets_ended_sessions() {
        let mut t = Tracker::default();
        t.observe("gone", AgentState::Working, 15, false);
        t.observe("gone", AgentState::Done, 16, false);
        t.observe("kept", AgentState::Working, 17, false);
        t.retain(|id| id == "kept");
        assert_eq!(t.indicator("gone"), None);
        assert_eq!(t.indicator("kept"), Some(Indicator::Working));
    }

    #[test]
    fn summaries_pick_the_most_urgent() {
        use Indicator::*;
        assert_eq!(Indicator::most_urgent([Working, Done]), Some(Done));
        assert_eq!(
            Indicator::most_urgent([Done, Question, Error]),
            Some(Question)
        );
        assert_eq!(Indicator::most_urgent([Working]), Some(Working));
        assert_eq!(Indicator::most_urgent([]), None);
    }

    #[test]
    fn rotations_are_distinct_and_in_a_fixed_order() {
        use Indicator::*;
        assert_eq!(
            Indicator::rotation([Working, Done, Done, Working]),
            vec![Done, Working]
        );
        assert_eq!(
            Indicator::rotation([Working, Done, Error, Question, Permission]),
            vec![Permission, Question, Error, Done, Working]
        );
        // Permission before Question, though `urgency` ranks them equal.
        assert_eq!(
            Indicator::rotation([Question, Permission]),
            vec![Permission, Question]
        );
        assert_eq!(Indicator::rotation([Done]), vec![Done]);
        assert!(Indicator::rotation([]).is_empty());
    }

    #[test]
    fn rotation_slots_turn_once_a_second_on_the_wall_clock() {
        assert_eq!(rotation_slot(0), 0);
        assert_eq!(rotation_slot(999), 0);
        assert_eq!(rotation_slot(1000), 1);
        assert_eq!(rotation_slot(2500), 2);
    }

    #[test]
    fn a_rotation_shows_each_indicator_in_turn() {
        use Indicator::*;
        let rotation = [Done, Working];
        assert_eq!(shown(&rotation, 0), Some(Done));
        assert_eq!(shown(&rotation, 1), Some(Working));
        assert_eq!(shown(&rotation, 2), Some(Done));
        // A single indicator is steady.
        for slot in 0..5 {
            assert_eq!(shown(&[Error], slot), Some(Error));
        }
        assert_eq!(shown(&[], 3), None);
    }

    #[test]
    fn the_ring_shows_only_what_is_in_progress() {
        use Indicator::*;
        let ring = |rotation: &[Indicator]| -> Vec<Option<Indicator>> {
            (0..6).map(|slot| ring_shown(rotation, slot)).collect()
        };
        // ✓ + working: a steady spin, never a blink.
        assert_eq!(ring(&[Done, Working]), vec![Some(Working); 6]);
        // ! + working alternates.
        assert_eq!(
            ring(&[Permission, Working]),
            [Some(Permission), Some(Working)].repeat(3)
        );
        // ! ✓ working: the ✓ slot holds the `!` before it.
        assert_eq!(
            ring(&[Permission, Done, Working]),
            [Some(Permission), Some(Permission), Some(Working)].repeat(2)
        );
        // ✓ first in the cycle holds the last in-progress one, wrapping.
        assert_eq!(
            ring(&[Error, Done]),
            vec![Some(Error); 6],
            "✗ + ✓ is a steady error"
        );
        assert_eq!(ring(&[Done]), vec![None; 6], "✓ alone is no ring");
        assert_eq!(ring(&[]), vec![None; 6]);
    }

    #[test]
    fn the_ring_follows_the_title_whenever_the_title_is_in_progress() {
        use Indicator::*;
        let rotation = Indicator::rotation([Working, Done, Question, Error, Permission]);
        for slot in 0..20 {
            let title = shown(&rotation, slot);
            if title != Some(Done) {
                assert_eq!(ring_shown(&rotation, slot), title, "slot {slot}");
            }
        }
    }

    /// Every glyph must be one cell wide, or a tmux status bar and the
    /// terminal drawing it disagree on where every later tab starts.
    #[test]
    fn every_glyph_is_one_cell_wide() {
        use unicode_width::UnicodeWidthStr;
        for spinner in SPINNERS {
            assert!(!spinner.frames.is_empty(), "{} has no frames", spinner.slug);
            for frame in spinner.frames {
                assert_eq!(frame.width(), 1, "{} frame {frame:?}", spinner.slug);
            }
        }
        for indicator in [
            Indicator::Permission,
            Indicator::Question,
            Indicator::Done,
            Indicator::Error,
        ] {
            assert_eq!(indicator.glyph(&SPINNERS[0], 0).width(), 1);
        }
    }

    #[test]
    fn unknown_settings_fall_back_to_offered_values() {
        assert_eq!(spinner("nope").slug, DEFAULT_SPINNER);
        assert_eq!(spinner("braille").slug, "braille");
        assert_eq!(speed(500), 500);
        assert_eq!(speed(0), 100);
        assert_eq!(speed(200), 200);
        assert_eq!(speed(250), 200);
        assert_eq!(speed(300), 300);
        assert_eq!(speed(99_999), 1500);
        assert_eq!(speed(1100), 1000);
    }

    /// The frame follows the clock, so two drawers agree without talking.
    #[test]
    fn frames_follow_the_clock() {
        assert_eq!(frame_at(0, 500), 0);
        assert_eq!(frame_at(499, 500), 0);
        assert_eq!(frame_at(500, 500), 1);
        assert_eq!(frame_at(1_600, 300), 5);
        let half = spinner("half-circle");
        assert_eq!(Indicator::Working.glyph(half, frame_at(1_000, 500)), "◑");
        assert_eq!(Indicator::Working.glyph(half, 4), "◐", "frames wrap");
    }

    /// The spike's two blind spots, closed by the screen: an Esc leaves
    /// "working" behind with no spinner on screen, and an approval leaves
    /// "permission" behind while the spinner is back.
    #[test]
    fn the_screen_corrects_what_hooks_cannot_see() {
        let mut t = Tracker::default();
        t.observe("s", AgentState::Working, 1, false);
        assert!(
            !t.screen("s", Screen::Prompt, false, true),
            "one miss is not enough"
        );
        assert!(
            t.screen("s", Screen::Prompt, false, true),
            "two misses end the spinner (Esc)"
        );
        assert_eq!(t.indicator("s"), None);
        // The correction holds until the plugin says something new — even the
        // same word, which is the next prompt after the Esc.
        assert!(!t.observe("s", AgentState::Working, 1, false), "no news");
        assert_eq!(t.indicator("s"), None);
        assert!(t.observe("s", AgentState::Working, 2, false));
        assert_eq!(t.indicator("s"), Some(Indicator::Working));

        t.observe("s", AgentState::Permission, 3, false);
        assert!(
            !t.screen("s", Screen::Other, false, true),
            "the dialog is still up"
        );
        assert!(!t.screen("s", Screen::Other, false, true));
        assert_eq!(t.indicator("s"), Some(Indicator::Permission));
        assert!(
            t.screen("s", Screen::Working, false, true),
            "spinner back: approved"
        );
        assert_eq!(t.indicator("s"), Some(Indicator::Working));
        // A spinner between misses resets the count.
        t.screen("s", Screen::Other, false, true);
        t.screen("s", Screen::Working, false, true);
        assert!(!t.screen("s", Screen::Other, false, true));
        assert_eq!(t.indicator("s"), Some(Indicator::Working));

        // Streaming text: no spinner line, but the pane keeps changing.
        t.observe("s", AgentState::Working, 10, false);
        for _ in 0..5 {
            assert!(
                !t.screen("s", Screen::Prompt, true, true),
                "still streaming"
            );
        }
        assert_eq!(t.indicator("s"), Some(Indicator::Working));
        t.screen("s", Screen::Prompt, false, true);
        assert!(
            t.screen("s", Screen::Prompt, false, true),
            "went still: interrupted"
        );
        assert_eq!(t.indicator("s"), None);

        // Finished, then work resumed with no hook (compaction, a blocking
        // Stop hook): the spinner line brings the spinner back; a merely
        // changing pane does not.
        t.observe("s", AgentState::Done, 11, false);
        assert!(
            !t.screen("s", Screen::Prompt, true, true),
            "drawing the last lines"
        );
        assert!(
            !t.screen("s", Screen::Working, false, true),
            "one sighting is not enough"
        );
        assert!(
            t.screen("s", Screen::Working, false, true),
            "spinner line: working again"
        );
        assert_eq!(t.indicator("s"), Some(Indicator::Working));

        // The race the retest caught: Stop fires before Claude redraws, so
        // the spinner line is briefly still up under a fresh "done". Until
        // the report has settled, that must not resume work or wipe the tick.
        t.observe("s", AgentState::Done, 12, false);
        assert_eq!(t.indicator("s"), Some(Indicator::Done));
        for _ in 0..4 {
            assert!(!t.screen("s", Screen::Working, true, false));
        }
        assert_eq!(t.indicator("s"), Some(Indicator::Done), "the tick survives");

        // Denied: the prompt is back, with no spinner and no hook.
        t.observe("s", AgentState::Question, 4, false);
        assert!(!t.screen("s", Screen::Prompt, false, true));
        assert!(
            t.screen("s", Screen::Prompt, false, true),
            "denied or cancelled"
        );
        assert_eq!(t.indicator("s"), None);
    }

    #[test]
    fn unseen_flags_survive_a_restart_through_the_seed() {
        let mut t = Tracker::default();
        t.seed_unseen("s", Indicator::Done);
        t.observe("s", AgentState::Done, 9, false);
        assert_eq!(t.indicator("s"), Some(Indicator::Done));
        assert!(t.watching());
        t.seed_unseen("x", Indicator::Working);
        assert_eq!(t.unseen("x"), None, "only done/error are seedable");
    }

    /// Screens captured from Claude Code 2.1.337 inside tmux.
    #[test]
    fn claude_screens_are_read_where_claude_draws_them() {
        let working = "\
● Creating made-by-claude.txt, sleeping 6 seconds, printing ok · 2s
  ⎿  $ touch made-by-claude.txt && sleep 6 && echo ok (3s)
✽ Embellishing… (5s · ↓ 114 tokens)
  ⎿  Tip: Use /color and /rename to tell your sessions apart
──────────────────────────────────────────────────────────── spike-session ─
❯
────────────────────────────────────────────────────────────────────────────
  cadu@host work (master) [Haiku 5.5 medium] ctx:4%
  -- INSERT -- ⏵⏵ auto mode on (shift+tab to cycle)";
        assert_eq!(classify(working), Some(Screen::Working));

        let done = "\
✽ Embellishing… (5s · ↓ 114 tokens) was the old line, quoted in output
● The command ran and printed ok.
✻ Crunched for 9s · done 7:21 PM
──────────────────────────────────────────────────────────── spike-perm ─
❯
────────────────────────────────────────────────────────────────────────────
  -- INSERT -- ⏸ manual mode on";
        assert_eq!(classify(done), Some(Screen::Prompt));

        let dialog = "\
────────────────────────────────────────────────────────────────────────────
 Bash command
 touch made-by-claude.txt && sleep 8 && echo ok
 Do you want to proceed?
 ❯ 1. Yes
   4. No
 Esc to cancel · Tab to amend
─────────────────────────────────────────────────────────────── spike-perm ─";
        assert_eq!(classify(dialog), Some(Screen::Other));

        assert_eq!(classify("bash-5.2$ ls\nfoo bar"), None, "not Claude");

        // After a denial, captured live: no spinner, the prompt is back.
        let denied = "\
❯ Use the Bash tool to run exactly: touch denied.txt && echo hi
  Did not run 1 call
  ⎿  $ touch denied.txt && echo hi
  ⎿  Interrupted · What should Claude do instead?
──────────────────────────────────────────────────────────── claude:demo:feature-a ─
❯
────────────────────────────────────────────────────────────────────────────
  -- INSERT -- ⏸ manual mode on";
        assert_eq!(classify(denied), Some(Screen::Prompt));

        // The question dialog, captured live.
        let question = "\
❯ Use the AskUserQuestion tool to ask me whether I prefer tea or coffee.
────────────────────────────────────────────────────────────────────────────
 ☐ Drink
Do you prefer tea or coffee?
❯ 1. Tea
  2. Coffee
────────────────────────────────────────────────────────────────────────────
Enter to select · ↑/↓ to navigate · Esc to cancel";
        assert_eq!(classify(question), Some(Screen::Other));
        // A to-do item as the spinner text, with the list between it and
        // the box; a compaction; a message line is not a spinner.
        let todo = "\
✶ Running the test suite… (12s · ↓ 2.1k tokens)
  ⎿  ☒ Write the parser
     ☐ Run the test suite
     ☐ Fix the flaky one

──────────────────────────────────────────────────────────── demo ─
❯ and also check the docs
────────────────────────────────────────────────────────────────────";
        assert_eq!(classify(todo), Some(Screen::Working));
        assert!(is_spinner_line("✻ Compacting conversation… (4s)"));
        assert!(
            !is_spinner_line("● Wrote it… (5 files)"),
            "a message, not a spinner"
        );
        assert!(above_input_box(todo).is_some_and(|text| !text.contains("also check the docs")));
        assert_eq!(above_input_box("no box here"), None);
        assert!(is_spinner_line("· Generating… (3s · ↓ 115 tokens)"));
        assert!(is_spinner_line("✢ Kneading…"));
        assert!(!is_spinner_line("✻ Crunched for 3s · done 7:18 PM"));
        assert!(!is_spinner_line("Loading… (5s)"), "no glyph");
        assert!(!is_spinner_line("● Wrote it… (and more)"));
    }
}
