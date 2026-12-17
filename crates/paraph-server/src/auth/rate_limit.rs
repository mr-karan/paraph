use std::collections::{HashMap, VecDeque};
use std::net::{IpAddr, Ipv6Addr};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use uuid::Uuid;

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

/// Lives for one demo process (one reset interval). Only admitted operations
/// allocate keys, so each map has at most `total_limit` entries.
pub(crate) struct DemoQuota {
    guest_limit: usize,
    total_limit: usize,
    doc_limit: usize,
    counts: Mutex<DemoCounts>,
}

#[derive(Default)]
struct DemoCounts {
    total: usize,
    guests: HashMap<uuid::Uuid, usize>,
    docs: HashMap<uuid::Uuid, usize>,
}

impl DemoQuota {
    pub(crate) fn new(guest_limit: usize, total_limit: usize, doc_limit: usize) -> Self {
        Self {
            guest_limit,
            total_limit,
            doc_limit,
            counts: Mutex::default(),
        }
    }

    pub(crate) fn admit(&self, guest: uuid::Uuid, doc: Option<uuid::Uuid>) -> bool {
        let mut counts = self.counts.lock().unwrap_or_else(|e| e.into_inner());
        if counts.total >= self.total_limit
            || counts.guests.get(&guest).copied().unwrap_or(0) >= self.guest_limit
            || doc.is_some_and(|id| counts.docs.get(&id).copied().unwrap_or(0) >= self.doc_limit)
        {
            return false;
        }
        counts.total += 1;
        *counts.guests.entry(guest).or_default() += 1;
        if let Some(id) = doc {
            *counts.docs.entry(id).or_default() += 1;
        }
        true
    }
}

/// Reservations include in-flight requests, so concurrent writers cannot take the last slot twice.
pub(crate) enum Reservation {
    Write {
        quota: Arc<DemoQuota>,
        guest: Uuid,
        doc: Option<Uuid>,
    },
    Signin {
        quota: Arc<GuestSignins>,
        ticket: Uuid,
    },
}

impl DemoQuota {
    pub(crate) fn reserve(self: &Arc<Self>, guest: Uuid, doc: Option<Uuid>) -> Option<Reservation> {
        self.admit(guest, doc).then(|| Reservation::Write {
            quota: self.clone(),
            guest,
            doc,
        })
    }
}

impl Reservation {
    pub(crate) fn refund(self) {
        match self {
            Self::Write { quota, guest, doc } => {
                let mut counts = quota.counts.lock().unwrap_or_else(|e| e.into_inner());
                counts.total -= 1;
                refund_count(&mut counts.guests, guest);
                if let Some(id) = doc {
                    refund_count(&mut counts.docs, id);
                }
            }
            Self::Signin { quota, ticket } => {
                quota
                    .0
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .retain(|entry| entry.ticket != ticket);
            }
        }
    }
}

fn refund_count(map: &mut HashMap<Uuid, usize>, id: Uuid) {
    let count = map.get_mut(&id).expect("reserved quota");
    *count -= 1;
    if *count == 0 {
        map.remove(&id);
    }
}

struct Signin {
    ticket: Uuid,
    at: Instant,
    network: Option<Ipv6Addr>,
}

/// Bounded by the interval-wide sign-in limit. The supervisor starts a new process at reset.
#[derive(Default)]
pub(crate) struct GuestSignins(Mutex<Vec<Signin>>);

/// The quota must be returned even if the upgrade fails or the task is cancelled.
pub(crate) struct SocketSlot(Option<Reservation>);

impl Drop for SocketSlot {
    fn drop(&mut self) {
        if let Some(slot) = self.0.take() {
            slot.refund();
        }
    }
}

impl DemoQuota {
    pub(crate) fn socket(self: &Arc<Self>, guest: Uuid) -> Option<SocketSlot> {
        self.reserve(guest, None).map(|slot| SocketSlot(Some(slot)))
    }
}

impl GuestSignins {
    pub(crate) fn reserve(
        self: &Arc<Self>,
        ip: Option<IpAddr>,
        limits: &crate::config::DemoConfig,
    ) -> Option<Reservation> {
        let network = ip.map(|ip| match ip.to_canonical() {
            IpAddr::V4(ip) => ip.to_ipv6_mapped(),
            IpAddr::V6(ip) => (u128::from(ip) & (u128::MAX << 72)).into(),
        });
        let mut entries = self.0.lock().unwrap_or_else(|e| e.into_inner());
        let now = Instant::now();
        if entries.len() >= limits.max_signins
            || entries
                .iter()
                .filter(|item| item.network == network)
                .count()
                >= limits.max_signins_per_network
            || entries
                .iter()
                .rev()
                .take_while(|item| now.duration_since(item.at) < Duration::from_secs(60))
                .count()
                >= limits.max_signins.div_ceil(4).max(60)
        {
            return None;
        }
        let ticket = Uuid::now_v7();
        entries.push(Signin {
            ticket,
            at: now,
            network,
        });
        Some(Reservation::Signin {
            quota: self.clone(),
            ticket,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn demo_quota_bounds_documents_guests_and_total_independently() {
        let quota = DemoQuota::new(1, 3, 2);
        let first = uuid::Uuid::now_v7();
        let doc = Some(uuid::Uuid::now_v7());
        assert!(quota.admit(first, doc));
        assert!(!quota.admit(first, None));
        assert!(quota.admit(uuid::Uuid::now_v7(), doc));
        assert!(!quota.admit(uuid::Uuid::now_v7(), doc));
        assert!(quota.admit(uuid::Uuid::now_v7(), None));
        assert!(!quota.admit(uuid::Uuid::now_v7(), None));
    }

    #[test]
    fn failed_reservation_releases_guest_document_and_global_slots() {
        let quota = Arc::new(DemoQuota::new(1, 1, 1));
        let guest = Uuid::now_v7();
        let doc = Some(Uuid::now_v7());
        let pending = quota.reserve(guest, doc).unwrap();
        assert!(quota.reserve(guest, doc).is_none());
        pending.refund();
        assert!(quota.reserve(guest, doc).is_some());
    }

    #[test]
    fn signin_prefix_cap_survives_minute_window_and_refunds_failures() {
        let limits = crate::config::DemoConfig {
            max_signins_per_network: 4,
            ..Default::default()
        };
        let quota = Arc::new(GuestSignins::default());
        let same_prefix = Some("2001:db8:1:10::1".parse().unwrap());
        for _ in 0..3 {
            quota.reserve(same_prefix, &limits).unwrap();
        }
        quota.reserve(same_prefix, &limits).unwrap().refund();
        quota.reserve(same_prefix, &limits).unwrap();
        for entry in quota.0.lock().unwrap().iter_mut() {
            entry.at -= Duration::from_secs(61);
        }
        assert!(quota
            .reserve(Some("2001:db8:1:ff::2".parse().unwrap()), &limits)
            .is_none());
        assert!(quota
            .reserve(Some("2001:db8:1:100::2".parse().unwrap()), &limits)
            .is_some());
    }

    #[test]
    fn guest_signins_bound_total_across_networks() {
        let limits = crate::config::DemoConfig {
            max_signins: 64,
            ..Default::default()
        };
        let limiter = Arc::new(GuestSignins::default());
        for host in 1..=60 {
            assert!(limiter
                .reserve(
                    Some(std::net::Ipv4Addr::new(192, 0, 2, host).into()),
                    &limits
                )
                .is_some());
        }
        assert!(limiter.reserve(None, &limits).is_none());
        for entry in limiter.0.lock().unwrap().iter_mut() {
            entry.at -= Duration::from_secs(61);
        }
        for _ in 0..4 {
            limiter.reserve(None, &limits).unwrap();
        }
        assert!(limiter.reserve(None, &limits).is_none());
    }

    #[test]
    fn socket_slots_bound_guests_and_total_until_drop() {
        let quota = Arc::new(DemoQuota::new(1, 2, 0));
        let guest = Uuid::now_v7();
        let slot = quota.socket(guest).unwrap();
        assert!(quota.socket(guest).is_none());
        let _other = quota.socket(Uuid::now_v7()).unwrap();
        assert!(quota.socket(Uuid::now_v7()).is_none());
        drop(slot);
        assert!(quota.socket(guest).is_some());
    }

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
