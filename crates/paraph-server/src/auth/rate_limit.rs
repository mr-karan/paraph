use std::collections::{HashMap, VecDeque};
use std::sync::Mutex;
use std::time::{Duration, Instant};

/// Bounded in-memory sliding-window rate limiter for auth and share-link unlock endpoints.
pub struct RateLimiter {
    max_requests: usize,
    window: Duration,
    max_keys: usize,
    buckets: Mutex<HashMap<String, VecDeque<Instant>>>,
}

impl RateLimiter {
    pub fn check_and_record_email(&self, normalized_email: &str) -> bool {
        self.check_and_record(&super::tokens::sha256_hex(normalized_email))
    }

    pub fn new(max_requests: usize, window: Duration, max_keys: usize) -> Self {
        Self {
            max_requests: max_requests.max(1),
            window,
            max_keys: max_keys.max(64),
            buckets: Mutex::new(HashMap::new()),
        }
    }

    /// Records one attempt for `key` and returns `true` if allowed, `false` if rate-limited.
    ///
    /// Flood-safe: never evicts active/throttled keys when `max_keys` is saturated; prunes expired
    /// entries first and fails closed (`false`) if capacity remains exhausted.
    pub fn check_and_record(&self, key: &str) -> bool {
        self.check_and_record_at(key, Instant::now())
    }

    fn check_and_record_at(&self, key: &str, now: Instant) -> bool {
        let mut guard = self.buckets.lock().unwrap_or_else(|e| e.into_inner());

        if let Some(bucket) = guard.get_mut(key) {
            while let Some(&front) = bucket.front() {
                if now.duration_since(front) >= self.window {
                    bucket.pop_front();
                } else {
                    break;
                }
            }
            if bucket.len() >= self.max_requests {
                return false;
            }
            bucket.push_back(now);
            return true;
        }

        if guard.len() >= self.max_keys {
            guard.retain(|_, timestamps| {
                while let Some(&front) = timestamps.front() {
                    if now.duration_since(front) >= self.window {
                        timestamps.pop_front();
                    } else {
                        break;
                    }
                }
                !timestamps.is_empty()
            });
            if guard.len() >= self.max_keys {
                return false;
            }
        }

        let mut bucket = VecDeque::with_capacity(1);
        bucket.push_back(now);
        guard.insert(key.to_owned(), bucket);
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn enforces_window_limit_and_key_bound() {
        let limiter = RateLimiter::new(3, Duration::from_secs(60), 64);
        assert!(limiter.check_and_record("ip:127.0.0.1"));
        assert!(limiter.check_and_record("ip:127.0.0.1"));
        assert!(limiter.check_and_record("ip:127.0.0.1"));
        assert!(!limiter.check_and_record("ip:127.0.0.1"));
        // Distinct key is unaffected.
        assert!(limiter.check_and_record("ip:10.0.0.1"));
    }

    #[test]
    fn email_buckets_store_fixed_length_digests() {
        let limiter = RateLimiter::new(1, Duration::from_secs(60), 64);
        let email = format!("{}@example.com", "a".repeat(242));
        assert!(limiter.check_and_record_email(&email));
        assert!(!limiter.check_and_record_email(&email));
        let buckets = limiter.buckets.lock().unwrap();
        let stored_key = buckets.keys().next().unwrap();
        assert_eq!(stored_key.len(), 64);
        assert!(stored_key.bytes().all(|byte| byte.is_ascii_hexdigit()));
    }

    #[test]
    fn flood_does_not_evict_throttled_keys_and_fails_closed() {
        let limiter = RateLimiter::new(2, Duration::from_millis(60), 64);
        let now = Instant::now();
        assert!(limiter.check_and_record_at("victim", now));
        assert!(limiter.check_and_record_at("victim", now));
        assert!(!limiter.check_and_record_at("victim", now));

        // Saturate the remaining 63 slots with distinct flood keys.
        for i in 0..63 {
            assert!(limiter.check_and_record_at(&format!("flood-{i}"), now));
        }

        // Additional unseen flood keys must fail closed rather than evicting active entries.
        assert!(!limiter.check_and_record_at("flood-overflow-1", now));
        assert!(!limiter.check_and_record_at("flood-overflow-2", now));

        // The original throttled key must remain blocked!
        assert!(!limiter.check_and_record_at("victim", now));

        // Once the window expires, expired entries are pruned and capacity recovers.
        let now = now + Duration::from_millis(60);
        assert!(limiter.check_and_record_at("flood-overflow-1", now));
        assert!(limiter.check_and_record_at("victim", now));
    }
}
