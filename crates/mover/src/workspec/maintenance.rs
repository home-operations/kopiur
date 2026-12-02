//! Maintenance payloads: [`MaintenanceOp`] and the owner-restamp decision.

use serde::{Deserialize, Serialize};

/// How aggressively the bootstrap mover's connect-to-existing self-heal (see
/// [`maintenance_restamp_target`]) may re-stamp a stale kopia maintenance
/// owner. Closed enum — a new policy cannot compile until every caller
/// accounts for it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum RestampPolicy {
    /// Re-stamp whenever the recorded owner differs from the desired one — the
    /// pre-M6 behavior. Safe for a repository with no cluster dimension: at
    /// most one cluster's operator ever bootstraps it, so any stale owner is
    /// either the ephemeral pod identity kopia auto-assigned on create, or an
    /// older-format stamp from THIS SAME operator — never another cluster's.
    #[default]
    AnyStale,
    /// Re-stamp ONLY when the recorded owner is empty, already the desired
    /// owner, or matches one of [`BootstrapRepositoryOp::maintenance_owner_aliases`](super::BootstrapRepositoryOp::maintenance_owner_aliases)
    /// — i.e. never clobber a foreign or unrecognized owner. Required once a
    /// repository has a cluster dimension (`identityDefaults.cluster` set): with
    /// `AnyStale`, every cluster restamping on every connect would each see the
    /// OTHER'S owner as "stale" and re-claim it — an infinite ping-pong on a
    /// shared repo. The tradeoff: an ancient/ephemeral owner this operator has
    /// never seen before is left alone rather than auto-clobbered, needing a
    /// one-time `ownership.takeoverPolicy: Force` — auto-clobber is exactly the
    /// behavior that is unsafe once more than one cluster can reach this repo.
    OwnFormatsOnly,
}

/// Decide whether the bootstrap mover should re-stamp the stable maintenance
/// owner on a *connect-to-existing* repository. Returns `Some(owner)` to stamp,
/// or `None` to leave the recorded owner alone.
///
/// `created` is `true` only for a repository this bootstrap run just CREATED —
/// its owner was already stamped unconditionally at create time, so this
/// self-heal never fires there (see the mover's create-path stamp).
///
/// `seeded` is `true` for a repository a `spec.seed` (issue #380) initialized or
/// FINISHED on this run without a `repository create` of its own — which is two
/// shapes, both needing the unconditional restamp for the same underlying
/// reason (the recorded owner is one no later pass would ever fix):
///
/// * **any blob-mode seed.** The `sync-to` copy carries the SOURCE cluster's
///   `kopia.maintenance` blob, so the repository arrives owned by an operator
///   that — this being disaster recovery — no longer exists.
/// * **a RESUMING migrate.** The repository was created by an EARLIER attempt,
///   so `created` is false on this pass; and that attempt died, quite possibly
///   before its own create-time stamp ran, leaving kopia's ephemeral pod
///   identity as owner.
///
/// Under [`RestampPolicy::OwnFormatsOnly`] (forced whenever
/// `identityDefaults.cluster` is set) such an owner is unrecognized, the
/// self-heal would decline to touch it, and maintenance would yield
/// indefinitely on a repository nobody else can claim. So a seeded repository
/// restamps unconditionally: it is semantically as fresh as a created one, even
/// though `created` stays `false` (only a `repository create` this run sets
/// that). A FIRST migrate does create the repository and takes the `created`
/// path instead.
///
/// Exhaustive over [`RestampPolicy`]:
/// * [`RestampPolicy::AnyStale`] — restamp whenever `current != desired`
///   (unconditional on a connect-to-existing; the pre-M6 rule).
/// * [`RestampPolicy::OwnFormatsOnly`] — the same staleness check, AND ONLY
///   when `current` is empty, or recognized as one of `aliases` (never a
///   foreign or unrecognized owner — including an ancient ephemeral one, which
///   needs a one-time `takeoverPolicy: Force` to move under this policy; see
///   the variant's doc for why auto-clobber is unsafe here).
///
/// Pulled out so the gate is unit-testable without spawning kopia, and shared
/// (via [`kopiur_mover::workspec`]) with the controller's in-process
/// (bare-path filesystem) restamp, which needs the identical decision.
pub fn maintenance_restamp_target<'a>(
    created: bool,
    seeded: bool,
    desired: Option<&'a str>,
    policy: RestampPolicy,
    aliases: &[String],
    current: &str,
) -> Option<&'a str> {
    let owner = desired?;
    if created || current == owner {
        return None;
    }
    if seeded {
        return Some(owner);
    }
    match policy {
        RestampPolicy::AnyStale => Some(owner),
        RestampPolicy::OwnFormatsOnly => {
            if current.is_empty() || aliases.iter().any(|a| a == current) {
                Some(owner)
            } else {
                None
            }
        }
    }
}

/// Payload for a maintenance run.
///
/// The controller decides *which* pass is due (full subsumes quick) and passes
/// the lease parameters down; the mover makes the lease decision because reading
/// the current holder requires repo access (`kopia maintenance info`), which the
/// controller does not have for object stores. ADR §3.7.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct MaintenanceOp {
    /// Which pass to run when the lease is held: quick (index/log) or full
    /// (content reclamation).
    pub mode: kopiur_kopia::MaintenanceMode,
    /// This `Maintenance`'s configured lease holder identity
    /// (`spec.ownership.owner`); compared against the repo's current holder.
    pub owner: String,
    /// Previous lease strings still recognized as SELF
    /// (`spec.ownership.ownerAliases`, M6 migration path) — see
    /// [`kopiur_api::maintenance::lease_held_by_other`]. Absent on old work
    /// specs (serde default).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub owner_aliases: Vec<String>,
    /// What to do if the lease is held by a *different* owner. ADR §3.7.
    #[serde(default)]
    pub takeover_policy: kopiur_api::TakeoverPolicy,
}
