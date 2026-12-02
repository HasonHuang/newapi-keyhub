use std::collections::{HashMap, VecDeque};
use std::time::{Duration, Instant};

use parking_lot::Mutex;

/// Sliding-window rate limiter.
///
/// Each key has a deque of timestamps. The limiter removes timestamps that
/// are older than the window.
pub struct RateLimiter {
    buckets: Mutex<HashMap<i64, VecDeque<Instant>>>,
}

impl RateLimiter {
    pub fn new() -> Self {
        Self {
            buckets: Mutex::new(HashMap::new()),
        }
    }

    /// Return true and record one event when the key is under the limit.
    pub fn allow(&self, key: i64, limit: usize, window: Duration) -> bool {
        let now = Instant::now();
        let mut buckets = self.buckets.lock();
        let (allowed, empty) = {
            let bucket = buckets.entry(key).or_default();
            while let Some(oldest) = bucket.front() {
                if now.duration_since(*oldest) >= window {
                    bucket.pop_front();
                } else {
                    break;
                }
            }
            if bucket.len() >= limit {
                (false, bucket.is_empty())
            } else {
                bucket.push_back(now);
                (true, false)
            }
        };
        if empty {
            buckets.remove(&key);
        }
        allowed
    }
}

impl Default for RateLimiter {
    fn default() -> Self {
        Self::new()
    }
}

#[cfg(test)]
mod tests {
    use std::thread::sleep;

    use super::*;

    #[test]
    fn rate_limiter_allows_then_blocks() {
        let limiter = RateLimiter::new();
        assert!(limiter.allow(1, 2, Duration::from_secs(60)));
        assert!(limiter.allow(1, 2, Duration::from_secs(60)));
        assert!(!limiter.allow(1, 2, Duration::from_secs(60)));
    }

    #[test]
    fn rate_limiter_uses_a_sliding_window() {
        let limiter = RateLimiter::new();
        assert!(limiter.allow(1, 1, Duration::from_millis(50)));
        assert!(!limiter.allow(1, 1, Duration::from_millis(50)));
        sleep(Duration::from_millis(60));
        assert!(limiter.allow(1, 1, Duration::from_millis(50)));
    }

    #[test]
    fn rate_limiter_keeps_keys_separate() {
        let limiter = RateLimiter::new();
        assert!(limiter.allow(1, 1, Duration::from_secs(60)));
        assert!(!limiter.allow(1, 1, Duration::from_secs(60)));
        assert!(limiter.allow(2, 1, Duration::from_secs(60)));
    }
}
