//! The single choke point for every point-read the webhook makes of an object
//! the admitted CR **references** (issue #677).
//!
//! Admission must not enforce that a referent exists. GitOps tools apply a
//! bundle in an order of their choosing (Flux sorts by kind, a rename lands the
//! new consumer before the new repository), and `--dry-run=server` runs the
//! webhook against a cluster that has none of the bundle yet. The Kubernetes
//! convention — and kopiur's — is to **admit** a dangling reference and let the
//! controller report it (`MissingDependency`) and retry until the referent
//! appears; the controllers already watch every referent kind and re-enqueue
//! the dependents when one is created.
//!
//! So every lookup returns a three-way [`Referent`], and each caller decides
//! exhaustively what `Missing` means for ITS check — never "deny":
//!
//! - **[`Referent::Found`]**: run the check against the live object.
//! - **[`Referent::Missing`]**: the API server answered 404. Admit; checks that
//!   need the referent are deferred to the controller (tenancy is re-enforced
//!   there — see `kopiur_controller::io::ensure_consumer_tenancy`),
//!   and the caller may attach [`missing_referent_warning`] so `kubectl apply`
//!   tells the user what will happen.
//! - **[`Referent::Unreadable`]**: any OTHER failure (403, 5xx, timeout, no
//!   transport). The caller keeps its pre-existing posture for that check:
//!   fail-closed for the tenancy gate (an RBAC/apiserver fault must not open a
//!   security boundary), fail-open for best-effort checks.
//!
//! ## The ratchet
//!
//! The `no_referent_point_read_bypasses_this_module` test scans every webhook
//! source file and fails the build if any non-test code awaits a kube point-read
//! (`.get(..).await`, `.get_opt(..).await`, …) outside this module. A new lookup
//! site therefore cannot silently reintroduce "NotFound ⇒ deny": it has to come
//! through [`fetch`] and handle `Missing` explicitly.

use std::fmt::Debug;

use kube::Api;
use serde::de::DeserializeOwned;

/// The outcome of reading a referenced object at admission.
#[derive(Debug)]
pub enum Referent<T> {
    /// The object exists; here it is.
    Found(T),
    /// The API server answered `404 NotFound`: the object does not exist (yet).
    Missing,
    /// Any other failure (RBAC, apiserver error, transport). Carries the error so a
    /// fail-closed caller can surface it verbatim.
    Unreadable(kube::Error),
}

impl<T> Referent<T> {
    /// Classify the result of a kube `get`. **Pure** — the one place the
    /// "is this a NotFound?" decision is made, so it is unit-tested directly.
    ///
    /// ```
    /// use kopiur_webhook::referent::Referent;
    /// let missing: Result<(), kube::Error> = Err(kube::Error::Api(
    ///     kube::core::Status::failure("gone", "NotFound").with_code(404).boxed(),
    /// ));
    /// assert!(matches!(Referent::from_get(missing), Referent::Missing));
    /// assert!(matches!(Referent::from_get(Ok::<_, kube::Error>(7)), Referent::Found(7)));
    /// ```
    pub fn from_get(result: Result<T, kube::Error>) -> Self {
        match result {
            Ok(obj) => Referent::Found(obj),
            Err(kube::Error::Api(status)) if status.is_not_found() => Referent::Missing,
            Err(e) => Referent::Unreadable(e),
        }
    }

    /// The object if it was found. For best-effort checks that skip on BOTH
    /// `Missing` and `Unreadable` (their historical `get_opt(..).ok().flatten()`
    /// posture); callers that must tell the two apart `match` instead.
    pub fn found(self) -> Option<T> {
        match self {
            Referent::Found(obj) => Some(obj),
            Referent::Missing | Referent::Unreadable(_) => None,
        }
    }

    /// `true` iff the API server confirmed the object does not exist.
    pub fn is_missing(&self) -> bool {
        matches!(self, Referent::Missing)
    }

    /// Map the found object, preserving `Missing`/`Unreadable`.
    pub fn map<U>(self, f: impl FnOnce(T) -> U) -> Referent<U> {
        match self {
            Referent::Found(obj) => Referent::Found(f(obj)),
            Referent::Missing => Referent::Missing,
            Referent::Unreadable(e) => Referent::Unreadable(e),
        }
    }
}

/// Point-read `name` through `api`, classified by [`Referent::from_get`].
///
/// This is the ONLY function in the webhook allowed to await a kube point-read
/// (enforced by the ratchet test below).
pub async fn fetch<K>(api: &Api<K>, name: &str) -> Referent<K>
where
    K: Clone + DeserializeOwned + Debug,
{
    Referent::from_get(api.get(name).await)
}

/// The admission warning for a reference whose target does not exist yet.
///
/// `field` is the spec path of the reference (`spec.sourceRef`), `what` the
/// human name of the target (`ClusterRepository "onsite"`). The text says what
/// was found, that the object was admitted anyway, and what happens next — the
/// what/why/fix rule applied to a non-blocking surface.
///
/// ```
/// let w = kopiur_webhook::referent::missing_referent_warning(
///     "spec.sourceRef", "ClusterRepository \"onsite\"",
/// );
/// assert!(w.starts_with("spec.sourceRef: ClusterRepository \"onsite\" does not exist yet"));
/// assert!(w.contains("MissingDependency"));
/// ```
pub fn missing_referent_warning(field: &str, what: &str) -> String {
    format!(
        "{field}: {what} does not exist yet. Admitted anyway: kopiur reports it as \
         MissingDependency and starts automatically once it is created (checks that need it, \
         including ClusterRepository allowedNamespaces, run then). If this is a typo, fix the \
         reference"
    )
}

#[cfg(test)]
mod tests;
