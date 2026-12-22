//! One background scan per target at a time, with one more owed when something
//! changed meanwhile.
//!
//! Nothing re-checks on a timer, so a change that lands while a scan runs must
//! queue one more scan rather than be dropped by the in-flight guard: the last
//! event of a burst would otherwise be lost for good.

use std::collections::HashSet;
use std::hash::Hash;

/// The scans of one kind, by target. Ask before starting one
/// ([`ScanQueue::request`]) and report every end ([`ScanQueue::finish`]), a
/// result that is then thrown away included, or the target is never scanned
/// again.
#[derive(Debug)]
pub struct ScanQueue<K> {
    running: HashSet<K>,
    owed: HashSet<K>,
}

impl<K> Default for ScanQueue<K> {
    fn default() -> Self {
        Self {
            running: HashSet::new(),
            owed: HashSet::new(),
        }
    }
}

impl<K: Eq + Hash + Clone> ScanQueue<K> {
    /// Ask for a scan of `key`. `true` means start it now; otherwise one is
    /// already running and another is owed when it ends, however many times it
    /// is asked for.
    #[must_use]
    pub fn request(&mut self, key: &K) -> bool {
        if self.running.insert(key.clone()) {
            return true;
        }
        self.defer(key);
        false
    }

    /// Owe a scan of `key` without starting one, running or not: something
    /// else is in the way for now. Whoever waits collects it with
    /// [`ScanQueue::take_owed`].
    pub fn defer(&mut self, key: &K) {
        self.owed.insert(key.clone());
    }

    /// The scan of `key` ended. `true` means another was asked for meanwhile
    /// and is now the caller's to start or drop.
    #[must_use]
    pub fn finish(&mut self, key: &K) -> bool {
        self.running.remove(key);
        self.take_owed(key)
    }

    /// Collect a scan owed to `key`, leaving a running one alone.
    #[must_use]
    pub fn take_owed(&mut self, key: &K) -> bool {
        self.owed.remove(key)
    }
}

#[cfg(test)]
impl<K: Eq + Hash + Clone> ScanQueue<K> {
    pub fn is_running(&self, key: &K) -> bool {
        self.running.contains(key)
    }

    pub fn is_idle(&self) -> bool {
        self.running.is_empty()
    }

    pub fn is_owed(&self, key: &K) -> bool {
        self.owed.contains(key)
    }

    /// Forget what runs, for a test that asks whether something started a scan.
    pub fn forget_running(&mut self) {
        self.running.clear();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_request_during_a_scan_is_owed_once_it_ends() {
        let mut queue = ScanQueue::default();
        assert!(queue.request(&"a"), "nothing runs: start");
        assert!(!queue.request(&"a"), "one runs: wait");
        assert!(queue.finish(&"a"), "and another is owed");
        assert!(queue.request(&"a"), "which can start now");
        assert!(!queue.finish(&"a"), "the debt was paid once");
    }

    #[test]
    fn several_requests_during_a_scan_collapse_into_one() {
        let mut queue = ScanQueue::default();
        assert!(queue.request(&1));
        for _ in 0..5 {
            assert!(!queue.request(&1));
        }
        assert!(queue.finish(&1));
        assert!(queue.request(&1));
        assert!(!queue.finish(&1));
    }

    #[test]
    fn targets_do_not_hold_each_other_up() {
        let mut queue = ScanQueue::default();
        assert!(queue.request(&"a"));
        assert!(queue.request(&"b"));
        assert!(!queue.request(&"a"));
        assert!(!queue.finish(&"b"), "a's request is not b's");
        assert!(queue.is_running(&"a"));
        assert!(queue.finish(&"a"));
    }

    #[test]
    fn a_scan_nobody_asked_again_owes_nothing() {
        let mut queue = ScanQueue::default();
        assert!(queue.request(&()));
        assert!(!queue.finish(&()));
        assert!(queue.is_idle());
        assert!(!queue.finish(&()), "ending twice is harmless");
    }

    /// The worktree scans wait for forestui's own create: nothing runs, the
    /// request is kept, and the end of the create collects it.
    #[test]
    fn a_deferred_scan_waits_to_be_collected() {
        let mut queue = ScanQueue::default();
        queue.defer(&7);
        assert!(queue.is_idle());
        assert!(queue.take_owed(&7));
        assert!(!queue.take_owed(&7));
    }
}
