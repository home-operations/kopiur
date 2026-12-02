//! Per-identity authorization for cache-backed reads.
//!
//! Objects in the shared stores were fetched by the UI's own ServiceAccount, so
//! the apiserver did not filter them for the caller — which means the cache path
//! has to re-establish what the impersonated path would have got for free. Every
//! cache read is gated by a `SubjectAccessReview` for that identity (cluster-wide
//! first, then per-namespace over the namespaces the stores actually hold), with
//! a short TTL so a revoked RoleBinding stops mattering in seconds.
//!
//! # The invariant
//!
//! A cache-backed answer must be a subset of what an impersonated request would
//! have returned. Everything here exists to keep that true:
//!
//! * The decision cache is keyed by the **whole** identity — user, groups *and*
//!   `extra` — so two callers who differ in any impersonated attribute can never
//!   share an answer. See [`SarKey`].
//! * A missing or ambiguous `status` fails **closed**. An authorizer that
//!   errored, or one with no opinion, is not an allow.
//! * The TTL is the only staleness window. It is deliberately short (the
//!   `KOPIUR_UI_SAR_TTL` default is a minute) because it is the lag between
//!   revoking someone's access and the UI honoring that.
//!
//! There is no negative-vs-positive asymmetry: denials are cached as eagerly as
//! allows. A denial that is not cached is a free amplification lever — an
//! unauthorized caller could turn one page load into a SAR per namespace on
//! every refresh.

use std::collections::{BTreeSet, HashMap};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use futures::{StreamExt as _, TryStreamExt as _};

use kopiur_ops::OpsError;

use crate::auth::identity::Identity;
use crate::metrics::UiMetrics;

mod decisions;
mod review;
mod sar_key;

use decisions::{Clock, Decisions, Reviewer};
use review::apiserver_reviewer;
pub use sar_key::SarKey;

/// The API group every Kopiur kind lives in. A `SubjectAccessReview` that named
/// the wrong group would ask about a different resource entirely and answer
/// confidently about nothing.
pub const KOPIUR_GROUP: &str = "kopiur.home-operations.com";

/// How much of a kind the caller may see.
///
/// Two variants, not a bare `BTreeSet`: "may list cluster-wide" is genuinely
/// different from "may list in exactly these namespaces". Collapsing them would
/// mean re-deriving the cluster-wide case from a namespace enumeration, which is
/// wrong the moment a namespace appears that the store has not seen yet.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Visibility {
    /// The caller may list this resource cluster-wide. Everything in the store
    /// is theirs to see, including cluster-scoped objects.
    All,
    /// The caller may list this resource only in these namespaces. Objects
    /// outside the set — and every cluster-scoped object, which has no
    /// namespace to match — are withheld.
    Namespaces(BTreeSet<String>),
}

/// How many per-namespace `SubjectAccessReview`s may be in flight at once for
/// one [`SarCache::visible_namespaces`] call.
///
/// A cold cross-namespace list asks one review per populated namespace. Issuing
/// them all at once is the shape most likely to trip apiserver flow control
/// exactly when the UI is cold; issuing them one at a time makes a
/// hundred-namespace fleet's first page load a hundred serial round trips. This
/// is the compromise.
const NAMESPACE_SAR_CONCURRENCY: usize = 8;

/// A bounded, TTL'd `SubjectAccessReview` cache, queried under the UI's own
/// ServiceAccount.
///
/// The client is deliberately the UI's own — `create` on `subjectaccessreviews`
/// is one of the two permissions the UI's ClusterRole grants (the other being
/// `impersonate`). Asking on the caller's behalf with an *impersonating* client
/// would answer "may this user create a SAR", which is a different and useless
/// question.
///
/// Concurrent identical questions are **single-flighted**: the first caller
/// posts the review and every other caller waits for that answer instead of
/// posting its own. Without it, one cold page load that fans out over N
/// namespaces across M concurrent requests is N×M reviews for what is really N
/// distinct questions.
pub struct SarCache {
    reviewer: Reviewer,
    decisions: Decisions,
    /// One lock per in-flight question. Entries are removed once the answer is
    /// cached, so this holds only questions currently being asked.
    in_flight: Mutex<HashMap<SarKey, Arc<tokio::sync::Mutex<()>>>>,
    metrics: Arc<UiMetrics>,
}

impl std::fmt::Debug for SarCache {
    /// Redacted: the decision map is keyed by real usernames and group
    /// memberships, which have no business in a log line.
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("SarCache")
            .field("ttl", &self.decisions.ttl)
            .field("size", &self.decisions.size)
            .field("entries", &self.decisions.len())
            .finish_non_exhaustive()
    }
}

impl SarCache {
    /// Build a cache that asks `client` and remembers up to `size` answers for
    /// `ttl` each.
    #[must_use]
    pub fn new(client: kube::Client, ttl: Duration, size: usize, metrics: Arc<UiMetrics>) -> Self {
        Self::with_reviewer(
            apiserver_reviewer(client),
            ttl,
            size,
            metrics,
            Arc::new(Instant::now),
        )
    }

    /// [`SarCache::new`] with the clock the TTL policy reads.
    ///
    /// The seam an integration test uses to drive expiry without sleeping.
    #[must_use]
    pub fn new_with_clock(
        client: kube::Client,
        ttl: Duration,
        size: usize,
        metrics: Arc<UiMetrics>,
        clock: Arc<dyn Fn() -> Instant + Send + Sync>,
    ) -> Self {
        Self::with_reviewer(apiserver_reviewer(client), ttl, size, metrics, clock)
    }

    /// The common constructor. Private because [`Reviewer`] is an internal seam.
    fn with_reviewer(
        reviewer: Reviewer,
        ttl: Duration,
        size: usize,
        metrics: Arc<UiMetrics>,
        clock: Clock,
    ) -> Self {
        Self {
            reviewer,
            decisions: Decisions::new(ttl, size, clock),
            in_flight: Mutex::new(HashMap::new()),
            metrics,
        }
    }

    /// May `id` perform `verb` on `resource` at this scope?
    ///
    /// Answers from the TTL cache when it can. On a miss, exactly one caller per
    /// distinct question posts the `SubjectAccessReview`; concurrent askers of
    /// the *same* question wait for that answer rather than piling on. Both
    /// outcomes are cached — a denial that is not cached is a free amplification
    /// lever, since an unauthorized caller could otherwise turn every page
    /// refresh into a review per namespace.
    ///
    /// # Errors
    ///
    /// [`OpsError`] if the SAR itself could not be created. That is a failure of
    /// the UI's own permissions or of the apiserver, and it is surfaced rather
    /// than degraded: an unanswerable authorization question must never be read
    /// as an allow.
    pub async fn allowed(
        &self,
        id: &Identity,
        verb: &'static str,
        resource: &'static str,
        namespace: Option<&str>,
        name: Option<&str>,
    ) -> Result<bool, OpsError> {
        let key = SarKey::new(id, verb, resource, namespace, name);
        if let Some(cached) = self.decisions.get(&key) {
            return Ok(cached);
        }

        // Single-flight. The guard is a `tokio::sync::Mutex` because it IS held
        // across the `.await` on the apiserver; the two `std::sync::Mutex`es
        // (the decision map and this registry) are only ever held for a map
        // operation and never across a yield point.
        let guard = self.flight_lock(&key);
        let _held = guard.lock().await;

        // Re-check under the guard: whoever we queued behind has by now stored
        // the answer, and this is what turns N concurrent askers into 1 review.
        if let Some(cached) = self.decisions.get(&key) {
            self.release_flight(&key);
            return Ok(cached);
        }

        match (self.reviewer)(key.clone()).await {
            Ok(allowed) => {
                self.metrics.inc_sar(allowed);
                self.decisions.put(key.clone(), allowed);
                self.metrics.set_sar_cache_size(self.decisions.len());
                self.release_flight(&key);
                Ok(allowed)
            }
            Err(e) => {
                // Nothing cached: a failed review must be re-asked, never
                // remembered as a deny.
                self.release_flight(&key);
                Err(e)
            }
        }
    }

    /// The single-flight guard for one question, creating it if absent.
    fn flight_lock(&self, key: &SarKey) -> Arc<tokio::sync::Mutex<()>> {
        let mut map = self
            .in_flight
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        Arc::clone(map.entry(key.clone()).or_default())
    }

    /// Drop the single-flight registry entry once nobody else is queued on it.
    ///
    /// `Arc::strong_count <= 2` means only this caller's handle and the map's
    /// own remain, so removing it cannot strand a waiter. Leaving it would make
    /// the registry the very unbounded map the decision cache was bounded to
    /// avoid.
    fn release_flight(&self, key: &SarKey) {
        let mut map = self
            .in_flight
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if map.get(key).is_some_and(|g| Arc::strong_count(g) <= 2) {
            map.remove(key);
        }
    }

    /// How much of `resource` `id` may list.
    ///
    /// Asks the cluster-wide question first — one review answers it for the
    /// common case of an operator or admin — and only falls back to
    /// per-namespace reviews when that is denied. `candidate_namespaces` bounds
    /// that fallback: it is the namespaces the stores actually hold objects in,
    /// so the cost is the size of the fleet's *populated* namespaces, not the
    /// cluster's.
    ///
    /// The fallback runs at most [`NAMESPACE_SAR_CONCURRENCY`] reviews at once.
    ///
    /// # Errors
    ///
    /// [`OpsError`] if any review could not be created; see [`Self::allowed`].
    pub async fn visible_namespaces(
        &self,
        id: &Identity,
        resource: &'static str,
        candidate_namespaces: &BTreeSet<String>,
    ) -> Result<Visibility, OpsError> {
        if self.allowed(id, "list", resource, None, None).await? {
            return Ok(Visibility::All);
        }

        // The stream yields OWNED namespaces, not `&String` borrowed from
        // `candidate_namespaces`. A closure whose returned future borrows its
        // argument is not general enough over lifetimes for rustc to prove once
        // this is awaited from an axum handler: it fails with "implementation of
        // `FnOnce` is not general enough" reported at the *route*, pointing
        // nowhere near here. Owning the `String` sidesteps it and costs nothing
        // on the allow path, which cloned it anyway.
        let visible: BTreeSet<String> = futures::stream::iter(
            candidate_namespaces
                .iter()
                .cloned()
                .collect::<Vec<String>>(),
        )
        .map(|namespace| async move {
            let allowed = self
                .allowed(id, "list", resource, Some(&namespace), None)
                .await?;
            Ok::<_, OpsError>(allowed.then_some(namespace))
        })
        .buffer_unordered(NAMESPACE_SAR_CONCURRENCY)
        .try_filter_map(|found| std::future::ready(Ok(found)))
        .try_collect()
        .await?;

        Ok(Visibility::Namespaces(visible))
    }
}

/// Keep only the objects `vis` permits.
///
/// Pure and total, so the filter that stands between the shared cache and a
/// caller is directly testable. Cluster-scoped objects carry no
/// `metadata.namespace`, so they survive [`Visibility::All`] and nothing else —
/// which is the correct reading: permission to list in some namespaces says
/// nothing about a cluster-scoped resource.
#[must_use]
pub fn filter_visible<K: kube::Resource>(items: Vec<Arc<K>>, vis: &Visibility) -> Vec<Arc<K>> {
    match vis {
        Visibility::All => items,
        Visibility::Namespaces(allowed) => items
            .into_iter()
            .filter(|obj| {
                kube::Resource::meta(obj.as_ref())
                    .namespace
                    .as_deref()
                    .is_some_and(|ns| allowed.contains(ns))
            })
            .collect(),
    }
}

#[cfg(test)]
mod tests;
