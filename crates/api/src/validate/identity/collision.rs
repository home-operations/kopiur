//! Admission-time identity COLLISION detection: two policies resolving to one
//! kopia identity in the same repository (ADR-0005 §6).

/// An already-admitted `SnapshotPolicy`'s identity, keyed for collision detection
/// (ADR-0005 §6). `repo_key` is a normalized repository identity (e.g.
/// `"ClusterRepository/shared"` or `"Repository/backups/nas"`) so two policies are
/// "the same repository" only when their keys match; `name` is the policy's
/// `namespace/name` for the actionable message.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ExistingIdentity {
    /// The other policy's resolved `username@hostname[:path]` identity string.
    pub identity: String,
    /// The other policy's normalized repository key.
    pub repo_key: String,
    /// `namespace/name` of the other policy (for the conflict message).
    pub name: String,
}

/// Detect whether a `SnapshotPolicy`'s resolved identity collides with an
/// already-admitted policy's identity **in the same repository** (ADR-0005 §6).
/// Pure so the decision is unit-tested; the webhook does the IO (list policies,
/// resolve each identity) and calls this. Returns the conflicting `namespace/name`
/// or `None`.
///
/// - `self_name` is the candidate's own `namespace/name`, skipped so a re-apply of
///   the same object never collides with itself.
/// - A collision requires BOTH the same `repo_key` AND the same `identity` string.
///
/// ```
/// use kopiur_api::validate::{detect_identity_collision, ExistingIdentity};
///
/// let existing = vec![ExistingIdentity {
///     identity: "pg@billing:/pvc/data".into(),
///     repo_key: "ClusterRepository/shared".into(),
///     name: "billing/pg-a".into(),
/// }];
/// // Same identity + same repo, different policy → collision.
/// assert_eq!(
///     detect_identity_collision("pg@billing:/pvc/data", "ClusterRepository/shared", "billing/pg-b", &existing),
///     Some("billing/pg-a".to_string()),
/// );
/// // Same identity but a DIFFERENT repository → no collision (separate snapshot history).
/// assert_eq!(
///     detect_identity_collision("pg@billing:/pvc/data", "Repository/billing/nas", "billing/pg-b", &existing),
///     None,
/// );
/// // Self (same name) is skipped.
/// assert_eq!(
///     detect_identity_collision("pg@billing:/pvc/data", "ClusterRepository/shared", "billing/pg-a", &existing),
///     None,
/// );
/// ```
pub fn detect_identity_collision(
    self_identity: &str,
    self_repo_key: &str,
    self_name: &str,
    existing: &[ExistingIdentity],
) -> Option<String> {
    existing
        .iter()
        .find(|e| e.name != self_name && e.repo_key == self_repo_key && e.identity == self_identity)
        .map(|e| e.name.clone())
}

/// A detected identity collision, naming WHICH `(identity, repository)` pair
/// collided — with a multi-repository policy contributing N pairs, the deny
/// message must say which member repository is the problem (the others may be
/// perfectly fine). Produced by [`detect_identity_collision_multi`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CollisionHit {
    /// `namespace/name` of the already-admitted conflicting policy.
    pub conflict: String,
    /// The resolved `username@hostname[:path]` identity that collided.
    pub identity: String,
    /// The normalized repository key the collision happened in.
    pub repo_key: String,
}

/// The N-pair generalization of [`detect_identity_collision`]: the candidate
/// policy contributes one `(identity, repo_key)` pair per member repository
/// (each identity resolved under THAT repository's `identityDefaults`), and a
/// collision is the FIRST pair that matches an existing pair. Loops the
/// single-pair kernel, so `N = 1` is exactly the old behavior.
///
/// ```
/// use kopiur_api::validate::{detect_identity_collision_multi, CollisionHit, ExistingIdentity};
///
/// let existing = vec![ExistingIdentity {
///     identity: "pg@billing:/pvc/data".into(),
///     repo_key: "ClusterRepository/shared".into(),
///     name: "billing/pg-a".into(),
/// }];
/// // The same identity in a DIFFERENT repository is fine; the pair that also
/// // lands in `ClusterRepository/shared` collides — and the hit names it.
/// let pairs = vec![
///     ("pg@billing:/pvc/data".to_string(), "Repository/billing/nas".to_string()),
///     ("pg@billing:/pvc/data".to_string(), "ClusterRepository/shared".to_string()),
/// ];
/// assert_eq!(
///     detect_identity_collision_multi(&pairs, "billing/pg-b", &existing),
///     Some(CollisionHit {
///         conflict: "billing/pg-a".into(),
///         identity: "pg@billing:/pvc/data".into(),
///         repo_key: "ClusterRepository/shared".into(),
///     }),
/// );
/// // Disjoint repositories → no collision at all.
/// let disjoint = vec![("pg@billing:/pvc/data".to_string(), "Repository/billing/nas".to_string())];
/// assert_eq!(detect_identity_collision_multi(&disjoint, "billing/pg-b", &existing), None);
/// ```
pub fn detect_identity_collision_multi(
    self_pairs: &[(String, String)],
    self_name: &str,
    existing: &[ExistingIdentity],
) -> Option<CollisionHit> {
    self_pairs.iter().find_map(|(identity, repo_key)| {
        detect_identity_collision(identity, repo_key, self_name, existing).map(|conflict| {
            CollisionHit {
                conflict,
                identity: identity.clone(),
                repo_key: repo_key.clone(),
            }
        })
    })
}

// --- Identity shape validation (kopia username@hostname:path contract) -------
