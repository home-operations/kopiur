//! The read-path inverse of the multi-cluster hostname default: classifying a
//! recorded kopia identity hostname against this cluster.

#[cfg(doc)]
use crate::common::IdentityDefaults;

/// Classification of a snapshot identity hostname relative to THIS cluster.
/// Kubernetes namespace names cannot contain `.`, so the FIRST `.` unambiguously
/// ends the namespace part of a `<namespace>.<cluster>` hostname. Total: with no
/// cluster identity every hostname is `Bare`; an empty namespace part (".east")
/// or empty suffix ("ns.") also classifies `Bare` (never a panic, never an
/// invalid empty namespace). Suffix comparison is case-sensitive.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HostClass<'a> {
    /// No dot (or cluster mode off): the legacy `hostname == namespace` form.
    Bare {
        /// The hostname verbatim (there is no separate suffix to strip).
        namespace: &'a str,
    },
    /// `<namespace>.<suffix>` where suffix == this cluster: written by us.
    OwnCluster {
        /// The part of the hostname before the first `.`.
        namespace: &'a str,
    },
    /// `<namespace>.<suffix>` with a different suffix: another cluster's.
    ForeignCluster {
        /// Everything after the first `.` (may itself contain further dots).
        suffix: &'a str,
    },
}

/// Classify a kopia identity `hostname` against `my_cluster`
/// ([`IdentityDefaults::cluster`], resolved from the consuming repository), so a
/// reader (retention pruning, discovered-`Snapshot` placement) can tell whether a
/// hostname it sees was written by this cluster, another cluster sharing the same
/// repository, or predates cluster identity entirely.
///
/// Total and pure — never panics, never fabricates an empty namespace:
/// - `my_cluster` is `None` or `""` (no cluster identity configured): always
///   [`HostClass::Bare`].
/// - No `.` in `hostname`: [`HostClass::Bare`].
/// - The part before the first `.` is empty (e.g. `".east"`), or the part after
///   is empty (e.g. `"ns."`): [`HostClass::Bare`] with the **whole** hostname as
///   `namespace` — these aren't well-formed `<namespace>.<cluster>` hostnames, so
///   classification declines to guess which part is which.
/// - The suffix (everything after the first `.`) exactly equals `my_cluster`:
///   [`HostClass::OwnCluster`].
/// - Otherwise: [`HostClass::ForeignCluster`] — note `"ns.east.x"` under cluster
///   `"east"` is `ForeignCluster { suffix: "east.x" }`, not `OwnCluster`; only an
///   **exact** suffix match is ours.
///
/// ```
/// use kopiur_api::identity::{HostClass, classify_hostname};
///
/// assert_eq!(
///     classify_hostname("billing.east", Some("east")),
///     HostClass::OwnCluster { namespace: "billing" }
/// );
/// assert_eq!(
///     classify_hostname("billing.west", Some("east")),
///     HostClass::ForeignCluster { suffix: "west" }
/// );
/// // No cluster identity configured => every hostname reads as legacy/bare.
/// assert_eq!(
///     classify_hostname("billing.east", None),
///     HostClass::Bare { namespace: "billing.east" }
/// );
/// ```
pub fn classify_hostname<'a>(hostname: &'a str, my_cluster: Option<&str>) -> HostClass<'a> {
    let my_cluster = match my_cluster {
        Some(c) if !c.is_empty() => c,
        _ => {
            return HostClass::Bare {
                namespace: hostname,
            };
        }
    };
    match hostname.split_once('.') {
        None => HostClass::Bare {
            namespace: hostname,
        },
        Some((namespace, suffix)) if namespace.is_empty() || suffix.is_empty() => HostClass::Bare {
            namespace: hostname,
        },
        Some((namespace, suffix)) if suffix == my_cluster => HostClass::OwnCluster { namespace },
        Some((_, suffix)) => HostClass::ForeignCluster { suffix },
    }
}
