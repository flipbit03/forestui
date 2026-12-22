//! Which sessions are being resumed right now, so that no second Claude starts
//! on one conversation while the first has not reported yet.

use super::RESUME_GAP;
use crate::services::live::LiveSession;
use std::collections::{HashMap, HashSet};
use std::time::Instant;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Hold {
    /// Its window is still being opened. However long tmux takes, nothing but
    /// its answer ends this, an answer past the timeout included.
    Opening,
    /// Its window was opened then, or may have been.
    Since(Instant),
}

/// The resumes under way. A session is shut to a second Resume first by its
/// *check* ("does a process already run it?"), then, once its Claude was
/// started, by a *hold*.
#[derive(Debug, Default)]
pub(super) struct Resumes {
    /// Sessions whose check is running, a deletion's included: neither may
    /// overtake the other. Apart from the holds, which a live scan may release
    /// while the check runs.
    checks: HashSet<String>,
    /// Sessions whose new Claude the live map does not show yet: until it
    /// reports, nothing else would stop another starting on the same
    /// conversation. A hold ends when a live scan shows the session (the
    /// card's Go to tab takes over), or at [`RESUME_GAP`] at the latest — a
    /// Claude that never came up frees it.
    holds: HashMap<String, Hold>,
    /// Where a held session was last seen before its resume (`LivePlace::
    /// key`): a scan already in flight may still show it there, and that
    /// sighting must not release the hold.
    stale_places: HashMap<String, String>,
}

impl Resumes {
    /// Whether a Resume of this session was just checked or started. Holds
    /// past the gap say nothing any more and are dropped here.
    pub fn is_opening(&mut self, session_id: &str) -> bool {
        self.holds.retain(|_, hold| match hold {
            Hold::Opening => true,
            Hold::Since(at) => at.elapsed() < RESUME_GAP,
        });
        self.is_held(session_id) || self.checks.contains(session_id)
    }

    pub fn is_held(&self, session_id: &str) -> bool {
        self.holds.contains_key(session_id)
    }

    pub fn begin_check(&mut self, session_id: &str) {
        self.checks.insert(session_id.to_string());
    }

    pub fn any_checks(&self) -> bool {
        !self.checks.is_empty()
    }

    pub fn end_check(&mut self, session_id: &str) {
        self.checks.remove(session_id);
    }

    /// Hold the session: a window for its Claude was just asked for.
    pub fn begin_open(&mut self, session_id: &str) {
        self.holds.insert(session_id.to_string(), Hold::Opening);
    }

    /// The window is there, or may be: from now on the live map can take over.
    pub fn hold(&mut self, session_id: &str) {
        self.holds
            .insert(session_id.to_string(), Hold::Since(Instant::now()));
    }

    /// Nothing was started after all: a retry must go through at once.
    pub fn release(&mut self, session_id: &str) {
        self.holds.remove(session_id);
    }

    /// The live map still shows the session where a Claude that just exited
    /// was. See [`Self::settle`].
    pub fn note_stale_place(&mut self, session_id: &str, place: String) {
        self.stale_places.insert(session_id.to_string(), place);
    }

    /// Release every hold the live map can take over: the session is in it —
    /// and not merely where the Claude that just exited was, which a scan
    /// already in flight still reports and which says nothing about the new
    /// one.
    pub fn settle(&mut self, live: &HashMap<String, LiveSession>) {
        let stale = &self.stale_places;
        self.holds.retain(|id, hold| match live.get(id) {
            None => true,
            // Whatever the map shows, it is not the window still to come.
            _ if *hold == Hold::Opening => true,
            Some(live) => stale.get(id) == Some(&live.place.key()),
        });
        let holds = &self.holds;
        self.stale_places.retain(|id, _| holds.contains_key(id));
    }
}

#[cfg(test)]
impl Resumes {
    pub fn is_checking(&self, session_id: &str) -> bool {
        self.checks.contains(session_id)
    }

    pub fn has_stale_places(&self) -> bool {
        !self.stale_places.is_empty()
    }
}
