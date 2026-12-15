//! A per-key rate limit over a sliding window of time.

use std::collections::{HashMap, VecDeque};
use std::sync::{Mutex, PoisonError};

/// At most `max` hits per key within `window_ms`; older hits no longer count.
pub struct SlidingLimit {
    max: usize,
    window_ms: i64,
    hits: Mutex<HashMap<String, VecDeque<i64>>>,
}

impl SlidingLimit {
    pub fn new(max: usize, window_ms: i64) -> SlidingLimit {
        SlidingLimit {
            max,
            window_ms,
            hits: Mutex::new(HashMap::new()),
        }
    }

    /// Counts a hit for `key` at `now`; false (and no count) when the key is at its limit.
    pub fn try_hit(&self, key: &str, now: i64) -> bool {
        let mut hits = self.hits.lock().unwrap_or_else(PoisonError::into_inner);
        let times = hits.entry(key.to_owned()).or_default();
        while times.front().is_some_and(|at| now - at >= self.window_ms) {
            times.pop_front();
        }
        if times.len() >= self.max {
            return false;
        }
        times.push_back(now);
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_limit_applies_per_key_and_lapses_with_the_window() {
        let limit = SlidingLimit::new(2, 1_000);
        assert!(limit.try_hit("a", 0));
        assert!(limit.try_hit("a", 10));
        assert!(!limit.try_hit("a", 20));
        assert!(limit.try_hit("b", 20));
        assert!(limit.try_hit("a", 1_000));
        assert!(!limit.try_hit("a", 1_005));
    }
}
