//! The seed progress/park condition messages and the migrate-source backend
//! park decision.

use kopiur_api::backend::Backend;

use super::context::SeedPark;

/// **Pure.** The message for the `Seeded=False`/`Seeding` progress condition
/// written while a seeding bootstrap Job is in flight.
pub(crate) fn seeding_message(source_description: &str, deadline_secs: i64) -> String {
    format!(
        "copying initial contents from {source_description}; phase stays Initializing \
         (Degraded while retrying) until done. Deadline {deadline_secs}s \
         (spec.seed.failurePolicy.activeDeadlineSeconds); see the bootstrap Job's logs for \
         progress."
    )
}

/// **Pure.** The park message when a migrate seed's SOURCE repository is
/// missing or not `Ready`.
pub(crate) fn waiting_for_seed_source_message(source_description: &str, why: &str) -> String {
    format!(
        "spec.seed source {source_description} can't be used: {why}. This repository \
         stays Pending until it can. Fix: get the source repository Ready, or point \
         spec.seed.from.repository at one that is."
    )
}

/// **Pure.** The park message for a migrate seed whose source is a BARE-PATH
/// filesystem repository.
///
/// Admission refuses a bare path for `seed.from.backend` and for the seeded
/// repository itself, but it cannot see through a `seed.from.repository`
/// reference to the source CR's backend — so this is the one bare-path arm that
/// has to be caught at reconcile time. It parks rather than launching because a
/// bare path is reachable only from the controller process: the seeding mover
/// would mount nothing, connect to a path that does not exist, and grind on
/// `SeedSourceNotFound` every two minutes forever.
pub(crate) fn bare_path_seed_source_message(source_description: &str, path: &str) -> String {
    format!(
        "spec.seed source {source_description} is a filesystem repository with no \
         `volume` (path `{path}`), which the seeding Job can't mount. Fix: give it a \
         `backend.filesystem.volume`, or seed from spec.seed.from.backend."
    )
}

/// **Pure.** Every refusal that can only be decided once a migrate seed's
/// SOURCE backend has been resolved from its `Repository`/`ClusterRepository`
/// reference.
///
/// All three of these rules ARE enforced at admission for a BLOB seed, where
/// the source backend is written inline and a spec-only validator can see it
/// (`validate_seed_blob_source` -> `SeedSourceSameAsRepository`,
/// `SeedMountPathCollision`, `validate_replication_auth`). A migrate seed hides
/// its source behind a reference admission cannot follow, so the same three
/// rules are re-applied here, against the resolved backend, using the SAME
/// shared helpers — the two arms of each rule cannot mean different things.
///
/// Extracted as a pure function so the decision (including WHICH gate row each
/// refusal parks on) is testable without a cluster; `arm_migrate_seed`
/// delegates and does nothing but turn `Some` into a park.
///
/// Order is deliberate, most-fundamental first: two backends that resolve to
/// the same storage are the same repository (so a shared filesystem path is a
/// consequence, not the problem), and only genuinely distinct repositories can
/// have a meaningful credential pairing.
pub(crate) fn migrate_source_backend_park(
    source_description: &str,
    local: &Backend,
    source: &Backend,
) -> Option<SeedPark> {
    use kopiur_api::validate::{
        AuthPairKind, replication_destination_differs, replication_filesystem_mount_collision,
        validate_replication_auth,
    };
    // 1. The source resolves to THIS repository's own storage. `repo_key`
    //    self-reference detection at admission is by CR NAME, so a second
    //    `Repository` CR over the same bucket/PVC sails through it — and a seed
    //    from it would read and write one location.
    if !replication_destination_differs(local, source) {
        return Some(SeedPark::source_not_usable(
            seed_source_same_storage_message(source_description, local),
        ));
    }
    // 2. Two DISTINCT filesystem repositories sharing one in-pod path. Both
    //    defaulting to `/repo` is the most probable authoring of a migrate
    //    seed, and the seeding Job mounts both — so without this the failure is
    //    a raw apiserver rejection of duplicate volumeMounts at Job-create
    //    time, with nothing on the CR to explain it.
    if let Some(path) = replication_filesystem_mount_collision(local, source) {
        return Some(SeedPark::source_not_usable(
            seed_mount_path_collision_message(source_description, &path),
        ));
    }
    // 3. The credentials cannot share one pod. Same argument order
    //    `validate_seed_blob_source` uses, which matters for the one-sided arms.
    if validate_replication_auth(local, source, AuthPairKind::Seed).is_err() {
        return Some(SeedPark {
            gate: &kopiur_api::gates::SEED_SOURCE_AUTH_CONFLICT_GATE,
            message: seed_source_auth_conflict_message(source_description, local, source),
        });
    }
    None
}

/// **Pure.** The park message for a migrate seed whose source repository
/// resolves to the SAME storage this repository is being created on.
pub(super) fn seed_source_same_storage_message(
    source_description: &str,
    local: &Backend,
) -> String {
    format!(
        "spec.seed source {source_description} uses the same {kind} storage as this \
         repository. Fix: point spec.seed.from.repository at the repository holding the \
         history, or remove spec.seed.",
        kind = local.kind_str()
    )
}

/// **Pure.** The park message for a migrate seed whose source repository shares
/// this repository's in-pod filesystem `path`.
pub(super) fn seed_mount_path_collision_message(source_description: &str, path: &str) -> String {
    format!(
        "spec.seed source {source_description} mounts at {path:?}, the same mountPath \
         as this repository. Fix: give one a different backend.filesystem.path (e.g. \
         /seed-source); this moves no data."
    )
}

/// **Pure.** The park message for a migrate seed whose LOCAL backend and
/// resolved SOURCE backend disagree on workload identity.
///
/// The VERDICT is `kopiur_api::validate::validate_replication_auth` — the same
/// function admission runs on a blob seed, so the two arms of the rule cannot
/// mean different things. Only the WORDING is rebuilt here, because this arm
/// has something admission cannot see: the seed source is a REFERENCE, so the
/// park has to name the `Repository`/`ClusterRepository` it resolved to before
/// any of this is actionable. It also names the federating ServiceAccount on
/// the one-sided arm, where the validator names neither.
pub(super) fn seed_source_auth_conflict_message(
    source_description: &str,
    local_backend: &Backend,
    source_backend: &Backend,
) -> String {
    use kopiur_api::creds::backend_workload_identity;
    // Exhaustive over the four pairings. Only the middle three can reach here
    // (the validator accepts a no-identity pair outright, and a both-federated
    // pair only when the two ServiceAccounts already agree), but the fourth
    // arm still has to say something true rather than be an `unreachable!` in
    // a reconcile path.
    let detail = match (
        backend_workload_identity(local_backend),
        backend_workload_identity(source_backend),
    ) {
        (Some((a, _)), Some((b, _))) => format!(
            "this repository uses ServiceAccount {:?} and the source uses {:?}",
            a.service_account_name, b.service_account_name
        ),
        (Some((a, _)), None) => format!(
            "this repository uses workload identity {:?} but the source uses a static \
             credential Secret",
            a.service_account_name
        ),
        (None, Some((b, _))) => format!(
            "the source uses workload identity {:?} but this repository uses a static \
             credential Secret",
            b.service_account_name
        ),
        (None, None) => "the two backends need different identities".to_string(),
    };
    format!(
        "spec.seed from {source_description} can't run: the seeding pod runs as one \
         ServiceAccount, but {detail}. Fix: use the same auth.workloadIdentity ServiceAccount on \
         both, or give both static credential Secrets in the bootstrap Job's namespace (the \
         operator's namespace for a ClusterRepository)."
    )
}
