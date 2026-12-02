//! The bounded, TTL'd decision map and the seams (clock, reviewer) that make it
//! testable without an apiserver.

use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use futures::future::BoxFuture;

use kopiur_ops::OpsError;

use super::SarKey;

/// Reads the wall clock. Injected so TTL expiry is testable without sleeping.
pub(super) type Clock = Arc<dyn Fn() -> Instant + Send + Sync>;

/// Posts one `SubjectAccessReview` and reports the answer.
///
/// A seam, not an abstraction: production has exactly one implementation (the
/// apiserver). It exists so the cache's own behaviour — single-flight, TTL,
/// eviction — can be tested by counting how many reviews actually escape it,
/// which is the only way to prove a de-duplication actually de-duplicates.
pub(super) type Reviewer =
    Arc<dyn Fn(SarKey) -> BoxFuture<'static, Result<bool, OpsError>> + Send + Sync>;

/// One cached decision.
///
/// `stored_at` is the moment the apiserver answered and is **never** refreshed
/// on a read. That is the difference between this and an idle-expiring cache
/// like `ClientCache`: the TTL here is the window in which a revoked RoleBinding
/// is still honoured, so extending it on use would let a continuously-active
/// session keep a stale allow forever — exactly the caller whose access being
/// revoked matters most.
#[derive(Debug, Clone, Copy)]
pub(super) struct Decision {
    allowed: bool,
    stored_at: Instant,
}

/// The bounded, TTL'd decision map, with no apiserver attached.
///
/// Split out from [`SarCache`] precisely so the expiry and eviction rules — the
/// parts that can silently over-serve a stale allow, or grow without limit — are
/// unit-testable with a fake clock and no `kube::Client`.
///
/// [`SarCache`]: super::SarCache
pub(super) struct Decisions {
    pub(super) ttl: Duration,
    /// Maximum entries retained. `0` disables caching outright (every question
    /// re-asks the apiserver), which is correct-but-slow rather than unbounded.
    pub(super) size: usize,
    clock: Clock,
    entries: Mutex<HashMap<SarKey, Decision>>,
}

impl Decisions {
    pub(super) fn new(ttl: Duration, size: usize, clock: Clock) -> Self {
        Self {
            ttl,
            size,
            clock,
            entries: Mutex::new(HashMap::new()),
        }
    }

    /// The cached decision for `key`, if one is present and still fresh.
    ///
    /// An expired entry is evicted on read rather than left behind.
    pub(super) fn get(&self, key: &SarKey) -> Option<bool> {
        let now = (self.clock)();
        let mut entries = self.lock();
        match entries.get(key) {
            Some(d) if Self::fresh(d, now, self.ttl) => Some(d.allowed),
            Some(_) => {
                entries.remove(key);
                None
            }
            None => None,
        }
    }

    /// Record a fresh decision, sweeping expired entries and evicting the
    /// oldest if the cache is full.
    ///
    /// Eviction is by `stored_at`, oldest first — NOT by least-recently-*used*.
    /// Since a read never refreshes `stored_at`, the oldest entry is also the
    /// one closest to expiring anyway, so this discards the least useful entry
    /// without needing a second timestamp. Every entry has a bounded lifetime
    /// regardless, so the worst an imperfect victim choice costs is one extra
    /// SAR.
    pub(super) fn put(&self, key: SarKey, allowed: bool) {
        let now = (self.clock)();
        let mut entries = self.lock();

        // Sweep first: entries that aged out are free to drop, and doing this
        // before evicting means a cache full of stale entries never evicts a
        // live one. This is also what keeps the map bounded when the cache is
        // large but traffic is thin — nothing else would ever read those keys
        // again to trigger evict-on-read.
        entries.retain(|_, d| Self::fresh(d, now, self.ttl));

        if self.size == 0 {
            return;
        }
        while entries.len() >= self.size {
            let Some(victim) = entries
                .iter()
                .min_by_key(|(_, d)| d.stored_at)
                .map(|(k, _)| k.clone())
            else {
                return;
            };
            entries.remove(&victim);
        }

        entries.insert(
            key,
            Decision {
                allowed,
                stored_at: now,
            },
        );
    }

    /// How many decisions are held, after sweeping expired ones.
    ///
    /// Reported on `kopiur_ui_sar_cache_size`; sweeping first means the gauge
    /// tracks what is actually usable rather than what was once inserted.
    pub(super) fn len(&self) -> usize {
        let now = (self.clock)();
        let mut entries = self.lock();
        entries.retain(|_, d| Self::fresh(d, now, self.ttl));
        entries.len()
    }

    /// Whether a decision stored at `stored_at` is still inside `ttl`.
    ///
    /// `duration_since` is saturating, so a clock that went backwards expires
    /// the entry rather than panicking.
    fn fresh(d: &Decision, now: Instant, ttl: Duration) -> bool {
        now.duration_since(d.stored_at) < ttl
    }

    /// Take the map lock, recovering from a poisoned mutex.
    ///
    /// A panic while holding this lock cannot corrupt the map — it is a plain
    /// `HashMap` of owned values with no cross-entry invariant — so refusing to
    /// authorize anything for the rest of the process would be a strictly worse
    /// outcome than continuing.
    pub(super) fn lock(&self) -> std::sync::MutexGuard<'_, HashMap<SarKey, Decision>> {
        self.entries
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }
}
