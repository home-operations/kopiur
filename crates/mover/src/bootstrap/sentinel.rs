//! The kopiur create-*policy* failure sentinels for the repository itself
//! (not-initialized, reinitialize-blocked, internal inconsistency) and the shared
//! actionable copy the mover and the controller both emit for them.

// Doc-link targets only (rustdoc resolves intra-doc links in this scope).
#[cfg(doc)]
use crate::status::FailureBlock;

/// Sentinel [`FailureBlock::kopia_error_class`] the mover writes when connect found
/// **no** repository at the backend and `spec.create.enabled` is `false`, so kopiur
/// declined to initialize one. The controller keys on this exact label
/// ([`crate::bootstrap`] is its single source of truth, shared with
/// `kopiur-controller`) to surface a dedicated, actionable `RepositoryNotInitialized`
/// condition rather than a bare kopia `NotFound`.
///
/// Deliberately **not** a [`kopiur_kopia::KopiaErrorClass`]: that enum classifies
/// kopia's *stderr*, whereas "the repo is simply absent and create is opt-out" is a
/// kopiur create-*policy* outcome, not a backend error.
pub const REPOSITORY_NOT_INITIALIZED_CLASS: &str = "RepositoryNotInitialized";

/// Stable, volatile-free actionable message for the
/// [`REPOSITORY_NOT_INITIALIZED_CLASS`] case. The controller uses it verbatim as a
/// condition message, so it must carry no per-attempt detail (no temp filenames):
/// what failed, why, and the two concrete fixes.
pub const REPOSITORY_NOT_INITIALIZED_MESSAGE: &str = "no kopia repository exists at this backend and spec.create.enabled is false. Fix: \
     set spec.create.enabled: true to create one, or point the backend at an existing \
     repository";

/// Sentinel [`FailureBlock::kopia_error_class`] the mover writes when connect found
/// **no** repository at the backend but the object has been `Ready` before (a pinned
/// `status.uniqueId`), so kopiur refuses to create a fresh empty repository over the
/// wiped one (issue #435).
///
/// The sibling of [`REPOSITORY_NOT_INITIALIZED_CLASS`], and split out from it
/// precisely because the two need OPPOSITE remediation copy: that one says "enable
/// create", which is actively wrong here — `spec.create.enabled` is usually already
/// `true`, and the real block is the never-recreate data-safety invariant. Also
/// deliberately not a [`kopiur_kopia::KopiaErrorClass`], for the same reason as its
/// sibling: this is a kopiur create-*policy* outcome, not kopia stderr.
pub const REPOSITORY_REINITIALIZE_BLOCKED_CLASS: &str = "RepositoryReinitializeBlocked";

/// The ` -n <namespace>` fragment for a `kubectl` command kopiur puts in front of
/// a user, or the empty string for a cluster-scoped object.
///
/// One producer, shared across the crate boundary (the controller's
/// `InvalidReinitializeAck` copy calls it too), because getting this wrong is not
/// cosmetic: `kubectl annotate clusterrepository shared -n kopiur-system ...`
/// simply fails, and the whole point of these messages is that the user can paste
/// them.
pub fn kubectl_namespace_flag(namespace: Option<&str>) -> String {
    namespace
        .filter(|ns| !ns.is_empty())
        .map(|ns| format!(" -n {ns}"))
        .unwrap_or_default()
}

/// The stable, volatile-free actionable message for
/// [`REPOSITORY_REINITIALIZE_BLOCKED_CLASS`] — the ONE producer of this text, shared
/// by the mover Job path and the controller's in-process bare-path connect arm.
///
/// Sharing is load-bearing, not tidiness: the controller writes it verbatim as a
/// condition message under [`patch_status_if_changed`]-style guards, so a single
/// byte of difference between the two paths would make every alternating reconcile a
/// real status write — a hot loop plus duplicate Events.
///
/// Shape rules, both deliberate:
/// * the `kubectl annotate` command comes FIRST, because Event notes are truncated
///   at 1024 bytes (`EVENT_NOTE_MAX_BYTES`) and the command is the one part that must
///   survive truncation;
/// * `namespace` is derived from the KIND by the caller (a `ClusterRepository` is
///   cluster-scoped ⇒ `None` ⇒ no `-n`), never from the work spec's `target_ref`,
///   whose namespace for a cluster repository is the OPERATOR's namespace and would
///   produce a command that does not work.
///
/// [`patch_status_if_changed`]: https://docs.rs/kopiur-controller
///
/// The ` -n <ns>` fragment comes from [`kubectl_namespace_flag`], shared with the
/// controller's `InvalidReinitializeAck` copy — every `kubectl` command kopiur
/// hands a user must scope the same way, and a cluster-scoped object must never
/// grow a `-n`.
pub fn reinitialize_blocked_message(
    kind: &str,
    name: &str,
    namespace: Option<&str>,
    unique_id: &str,
    also_spec_disabled: bool,
) -> String {
    let ns = kubectl_namespace_flag(namespace);
    let annotation = kopiur_api::consts::ALLOW_REINITIALIZE_ANNOTATION;
    let also = if also_spec_disabled {
        "; spec.create.enabled is also false and must be true"
    } else {
        ""
    };
    // `--overwrite`: the annotation is documented as safe to leave in a GitOps
    // manifest, so it is routinely already present (a stale value from the last
    // re-initialize); without the flag kubectl refuses with "already has a value"
    // and the user is sent round the loop once more. The sibling
    // `InvalidReinitializeAck` command carries it for the same reason.
    format!(
        "To re-initialize, run: kubectl annotate {kind} {name}{ns} {annotation}={unique_id} \
         --overwrite (this discards the old repository's history). No kopia repository exists \
         at this backend, but this {kind} was Ready before (status.uniqueId={unique_id}), so \
         kopiur will not create an empty one over it{also}. If the wipe was not deliberate, \
         restore the backend instead."
    )
}

/// Sentinel [`FailureBlock::kopia_error_class`] for a state the mover believes
/// is unreachable having reached it anyway — a broken internal invariant, not
/// anything about the repository or its backend.
///
/// Deliberately **terminal**. Every other bootstrap failure class describes a
/// world that can change (a source that will exist later, a copy that will
/// finish), so retrying them is progress. This one describes the mover
/// disagreeing with itself: the same inputs produce the same contradiction on
/// every attempt, so a retryable classification would spin a Job every two
/// minutes forever while hiding the bug behind it. Failing terminally puts the
/// message somewhere a human reads.
pub const BOOTSTRAP_INTERNAL_INCONSISTENCY_CLASS: &str = "BootstrapInternalInconsistency";
