//! The impersonation layer: the outermost middleware on every apiserver call.
//!
//! It removes every inbound `Impersonate-*` header before inserting its own, so a
//! caller can never choose the identity kopiur-ui asserts, and hands back a
//! per-identity `kube::Client` from a bounded LRU cache. The bound is not a
//! latency optimisation: each client owns a connection pool, so an unbounded
//! cache would be an unbounded socket and memory footprint keyed by whatever
//! usernames the proxy sends.
//!
//! # Why the layer is outermost, and why the base config is sanitized
//!
//! `kube::client::ClientBuilder::with_layer` wraps the stack it is given, so a
//! layer added last is the *outermost* one and therefore runs **first** on the
//! outbound path. That is what makes the strip total in the direction that
//! matters: a caller's inbound `Impersonate-*` headers are removed before any
//! inner layer — including kube's own `ExtraHeadersLayer` — has seen the request,
//! so nothing downstream can be confused by them.
//!
//! Running first also means this layer cannot *undo* what an inner layer adds
//! afterwards. Exactly one inner layer emits `Impersonate-*`: kube's
//! `ExtraHeadersLayer`, which `extra_headers_layer()` populates from
//! `Config::auth_info.impersonate` / `.impersonate_groups` and from
//! `Config::headers`, and whose `call` does `headers.extend(...)` — an *append*.
//! A base `kube::Config` inferred from a kubeconfig with `as-groups:
//! [system:masters]` would therefore union `system:masters` onto every request
//! this cache ever builds, no matter what identity the layer asserted.
//!
//! [`sanitize_base`] closes that: `ClientCache::new` clears all four
//! `auth_info.impersonate*` fields and drops any `impersonate-*` from
//! `Config::headers`, so the inner layer has nothing left to append. The
//! guarantee is not "we leave those fields alone" — it is "we empty them".
//!
//! The same stack carries `Client::connect`, so a browse session's `pods/exec` is
//! impersonated exactly like a `GET`.

use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use std::task::{Context, Poll};
use std::time::{Duration, Instant};

use http::Request;
use http::header::{HeaderMap, HeaderName, HeaderValue};
use tower::{Layer, Service};

use crate::config::CacheLimits;

use super::identity::Identity;

/// Prefix of every header the apiserver reads as an impersonation instruction.
const IMPERSONATE_PREFIX: &str = "impersonate-";

/// `Impersonate-User`.
const IMPERSONATE_USER: &str = "impersonate-user";

/// `Impersonate-Group`, repeated once per group.
const IMPERSONATE_GROUP: &str = "impersonate-group";

/// Prefix of `Impersonate-Extra-<key>`.
const IMPERSONATE_EXTRA_PREFIX: &str = "impersonate-extra-";

/// Which part of an identity could not be turned into a header.
///
/// An enum rather than a string so a new impersonation header cannot be added
/// without every reader of this error accounting for it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum IdentityHeaderKind {
    /// `Impersonate-User`.
    User,
    /// `Impersonate-Group`.
    Group,
    /// `Impersonate-Extra-<key>` — the key or one of its values.
    Extra,
}

impl std::fmt::Display for IdentityHeaderKind {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self {
            Self::User => "user",
            Self::Group => "group",
            Self::Extra => "userextra",
        })
    }
}

/// An identity that cannot be expressed as impersonation headers.
///
/// [`super::identity::extract_identity`] restricts every principal to visible
/// ASCII, so this is unreachable for anything that came through the middleware —
/// it exists because the *failure mode* of not having it is catastrophic. Dropping
/// a bad value and carrying on would send a request with no `Impersonate-User`,
/// which the apiserver executes as **the UI's own ServiceAccount**: a fail-open
/// straight past the impersonation guarantee. Refusing to build the layer at all
/// turns that into a 500.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error(
    "the caller's {what} {value:?} is not a valid impersonation header, so the request was \
     refused. \
     Fix: this is a kopiur-ui bug; report it at https://github.com/home-operations/kopiur/issues"
)]
pub struct InvalidIdentityHeader {
    /// Which impersonation header could not be built.
    pub what: IdentityHeaderKind,
    /// The offending value (or, for an extra, the offending key).
    pub value: String,
}

/// Asserts one identity on every request that passes through it.
///
/// The header list is computed once, when the layer is built, so the per-request
/// work is a fixed number of `remove`/`append` calls with no allocation.
#[derive(Clone, Debug)]
pub struct ImpersonateLayer {
    headers: Arc<[(HeaderName, HeaderValue)]>,
}

impl ImpersonateLayer {
    /// Build the layer that asserts `identity`, emitting only the `userextras`
    /// keys named in `extra_keys`.
    ///
    /// Fails — rather than degrading — on any value that cannot become a header;
    /// see [`InvalidIdentityHeader`] for why a partial identity is worse than no
    /// request at all.
    pub fn new(identity: &Identity, extra_keys: &[String]) -> Result<Self, InvalidIdentityHeader> {
        let mut headers: Vec<(HeaderName, HeaderValue)> = Vec::new();

        headers.push((
            HeaderName::from_static(IMPERSONATE_USER),
            header_value(&identity.user, IdentityHeaderKind::User)?,
        ));
        for group in &identity.groups {
            headers.push((
                HeaderName::from_static(IMPERSONATE_GROUP),
                header_value(group, IdentityHeaderKind::Group)?,
            ));
        }
        for key in extra_keys {
            let Some(values) = identity.extra.get(key) else {
                continue;
            };
            let name =
                HeaderName::try_from(format!("{IMPERSONATE_EXTRA_PREFIX}{key}")).map_err(|_| {
                    InvalidIdentityHeader {
                        what: IdentityHeaderKind::Extra,
                        value: key.clone(),
                    }
                })?;
            for value in values {
                headers.push((
                    name.clone(),
                    header_value(value, IdentityHeaderKind::Extra)?,
                ));
            }
        }

        Ok(Self {
            headers: headers.into(),
        })
    }

    /// The headers this layer will assert, in the order it asserts them.
    ///
    /// Exposed so the impersonation contract can be asserted directly, without
    /// standing up a service stack.
    pub fn headers(&self) -> &[(HeaderName, HeaderValue)] {
        &self.headers
    }
}

/// Convert one identity value into a header value.
fn header_value(
    value: &str,
    what: IdentityHeaderKind,
) -> Result<HeaderValue, InvalidIdentityHeader> {
    HeaderValue::from_str(value).map_err(|_| InvalidIdentityHeader {
        what,
        value: value.to_string(),
    })
}

/// Strip every impersonation instruction out of a base `kube::Config`.
///
/// The UI's own credentials are the only thing the base config is allowed to
/// carry. Anything in `auth_info.impersonate*` — a kubeconfig with `as:` /
/// `as-groups:`, most plausibly a developer's own file picked up by
/// `Config::infer` — is emitted by kube's inner `ExtraHeadersLayer` and *appended*
/// to whatever [`ImpersonateLayer`] asserted, so it would silently union extra
/// groups (up to and including `system:masters`) onto every caller's requests.
/// The same goes for a hand-set `impersonate-*` in `Config::headers`.
///
/// Called by [`ClientCache::new`], so no caller has to remember it.
pub fn sanitize_base(mut config: kube::Config) -> kube::Config {
    config.auth_info.impersonate = None;
    config.auth_info.impersonate_uid = None;
    config.auth_info.impersonate_groups = None;
    config.auth_info.impersonate_user_extra = None;
    config
        .headers
        .retain(|(name, _)| !name.as_str().starts_with(IMPERSONATE_PREFIX));
    config
}

impl<S> Layer<S> for ImpersonateLayer {
    type Service = Impersonate<S>;

    fn layer(&self, inner: S) -> Self::Service {
        Impersonate {
            inner,
            headers: Arc::clone(&self.headers),
        }
    }
}

/// The service [`ImpersonateLayer`] produces.
#[derive(Clone)]
pub struct Impersonate<S> {
    inner: S,
    headers: Arc<[(HeaderName, HeaderValue)]>,
}

impl<S, B> Service<Request<B>> for Impersonate<S>
where
    S: Service<Request<B>>,
{
    type Response = S::Response;
    type Error = S::Error;
    type Future = S::Future;

    fn poll_ready(&mut self, cx: &mut Context<'_>) -> Poll<Result<(), Self::Error>> {
        self.inner.poll_ready(cx)
    }

    fn call(&mut self, mut req: Request<B>) -> Self::Future {
        set_impersonation(req.headers_mut(), &self.headers);
        self.inner.call(req)
    }
}

/// Replace every `Impersonate-*` header with exactly `headers`.
///
/// Strip first, then write. Removing by name clears *all* values under that name,
/// which is what makes a repeated `Impersonate-Group` from a caller disappear
/// rather than merge with ours.
fn set_impersonation(headers: &mut HeaderMap, wanted: &[(HeaderName, HeaderValue)]) {
    let inbound: Vec<HeaderName> = headers
        .keys()
        .filter(|name| name.as_str().starts_with(IMPERSONATE_PREFIX))
        .cloned()
        .collect();
    for name in inbound {
        headers.remove(&name);
    }
    for (name, value) in wanted {
        headers.append(name, value.clone());
    }
}

/// The canonical form of an [`Identity`], used as the cache key.
///
/// Two callers share a client only if the apiserver would see them as the same
/// subject: same user, same set of groups, same `userextras`. Ordering is
/// normalised so that a proxy listing groups in a different order on two requests
/// does not build two clients — `Identity` already sorts and dedupes its groups,
/// and this re-establishes the invariant for identities built by other means.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
struct IdentityKey {
    user: String,
    groups: Vec<String>,
    extras: Vec<(String, Vec<String>)>,
}

impl IdentityKey {
    fn new(identity: &Identity) -> Self {
        let mut groups = identity.groups.clone();
        groups.sort_unstable();
        groups.dedup();
        // `extra` is a BTreeMap, so key order is already canonical; only the
        // values need normalising.
        let extras = identity
            .extra
            .iter()
            .map(|(k, v)| {
                let mut values = v.clone();
                values.sort_unstable();
                values.dedup();
                (k.clone(), values)
            })
            .collect();
        Self {
            user: identity.user.clone(),
            groups,
            extras,
        }
    }
}

/// One cached client and when it was last handed out.
struct Entry {
    client: kube::Client,
    last_used: Instant,
}

/// A bounded, idle-expiring cache of impersonating `kube::Client`s.
///
/// Hand-rolled rather than pulled from a crate because the policy is three lines
/// and the alternative is a new dependency in the one crate whose dependency
/// surface is a security argument. `std::sync::Mutex`, not `tokio`'s: every
/// operation is a map lookup plus, on a miss, building a client — no `.await`
/// ever happens while the lock is held, so the lock cannot be held across a yield
/// point.
pub struct ClientCache {
    base: kube::Config,
    limits: CacheLimits,
    extra_keys: Arc<[String]>,
    entries: Mutex<HashMap<IdentityKey, Entry>>,
    /// Injectable so the idle-expiry policy is testable without sleeping.
    clock: Box<dyn Fn() -> Instant + Send + Sync>,
}

impl std::fmt::Debug for ClientCache {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ClientCache")
            .field("cluster_url", &self.base.cluster_url)
            .field("limits", &self.limits)
            .field("extra_keys", &self.extra_keys)
            .field("entries", &self.len())
            .finish()
    }
}

/// Why a per-identity client could not be built.
#[derive(Debug, thiserror::Error)]
pub enum ClientBuildError {
    /// The identity cannot be expressed as impersonation headers.
    #[error(transparent)]
    InvalidIdentity(#[from] InvalidIdentityHeader),

    /// kube refused to build a client from the base configuration (TLS material,
    /// proxy settings, a malformed cluster URL).
    #[error(
        "kopiur-ui could not build a Kubernetes client: {0}. \
         Fix: check the UI's ServiceAccount token mount and any KUBECONFIG/proxy settings, \
         then restart it"
    )]
    Kube(#[from] kube::Error),
}

impl ClientCache {
    /// Build a cache over `base` — the in-cluster (or inferred) config `main`
    /// resolved, whose credentials are the UI's own ServiceAccount.
    ///
    /// `base` is passed through [`sanitize_base`] first: any impersonation the
    /// configuration itself carries would be *appended* by kube's inner
    /// `ExtraHeadersLayer` to whatever identity a client asserts, so it is cleared
    /// here rather than assumed absent.
    pub fn new(base: kube::Config, limits: CacheLimits, extra_keys: Vec<String>) -> Self {
        Self::with_clock(base, limits, extra_keys, Box::new(Instant::now))
    }

    /// [`ClientCache::new`] with the clock the idle-expiry policy reads.
    pub fn with_clock(
        base: kube::Config,
        limits: CacheLimits,
        extra_keys: Vec<String>,
        clock: Box<dyn Fn() -> Instant + Send + Sync>,
    ) -> Self {
        Self {
            base: sanitize_base(base),
            limits,
            extra_keys: extra_keys.into(),
            entries: Mutex::new(HashMap::new()),
            clock,
        }
    }

    /// The client that speaks to the apiserver as `identity`.
    ///
    /// Cheap and safe to call per request: a hit clones an `Arc`-backed
    /// `kube::Client`, and a miss builds one under the lock so that two
    /// simultaneous first requests from the same person cannot produce two
    /// connection pools.
    pub fn client_for(&self, identity: &Identity) -> Result<kube::Client, ClientBuildError> {
        let now = (self.clock)();
        let key = IdentityKey::new(identity);
        let mut entries = self.lock();
        Self::expire(&mut entries, now, self.limits.ttl);

        if let Some(entry) = entries.get_mut(&key) {
            entry.last_used = now;
            return Ok(entry.client.clone());
        }

        let client = self.build(identity)?;
        // A size of zero disables caching outright rather than meaning "one":
        // every request then builds its own client, which is slow but correct.
        if self.limits.size > 0 {
            Self::make_room(&mut entries, self.limits.size);
            entries.insert(
                key,
                Entry {
                    client: client.clone(),
                    last_used: now,
                },
            );
        }
        Ok(client)
    }

    /// Whether a client for this identity is currently cached.
    #[cfg(test)]
    fn contains(&self, identity: &Identity) -> bool {
        let now = (self.clock)();
        let mut entries = self.lock();
        Self::expire(&mut entries, now, self.limits.ttl);
        entries.contains_key(&IdentityKey::new(identity))
    }

    /// How many clients are currently cached, after expiring idle entries.
    ///
    /// Reported on `kopiur_ui_identity_cache_size`; expiring first means that
    /// gauge tracks what is actually held rather than what was once inserted.
    pub fn len(&self) -> usize {
        let now = (self.clock)();
        let mut entries = self.lock();
        Self::expire(&mut entries, now, self.limits.ttl);
        entries.len()
    }

    /// Whether the cache holds nothing.
    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    /// Build one impersonating client from the sanitized base config.
    fn build(&self, identity: &Identity) -> Result<kube::Client, ClientBuildError> {
        let layer = ImpersonateLayer::new(identity, &self.extra_keys)?;
        Ok(kube::client::ClientBuilder::try_from(self.base.clone())?
            .with_layer(&layer)
            .build())
    }

    /// Take the entries lock, recovering from a poisoned mutex.
    ///
    /// A panic while the lock was held cannot have left a *torn* map — the guarded
    /// value is a plain `HashMap` and every mutation is a single call — so
    /// refusing to serve requests forever afterwards would turn one panicked
    /// request into an outage.
    fn lock(&self) -> std::sync::MutexGuard<'_, HashMap<IdentityKey, Entry>> {
        self.entries.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// Drop entries that have not been used within `ttl`.
    ///
    /// Idle expiry, not absolute: a person browsing continuously keeps one client,
    /// and someone who logged off an hour ago stops occupying a connection pool.
    fn expire(entries: &mut HashMap<IdentityKey, Entry>, now: Instant, ttl: Duration) {
        entries.retain(|_, entry| now.saturating_duration_since(entry.last_used) < ttl);
    }

    /// Evict least-recently-used entries until one more fits under `size`.
    fn make_room(entries: &mut HashMap<IdentityKey, Entry>, size: usize) {
        while entries.len() >= size {
            let Some(victim) = entries
                .iter()
                .min_by_key(|(_, entry)| entry.last_used)
                .map(|(key, _)| key.clone())
            else {
                return;
            };
            entries.remove(&victim);
        }
    }
}

#[cfg(test)]
mod tests;
