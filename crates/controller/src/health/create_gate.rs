//! Part A — the data-safety create gate, and the re-initialize acknowledgement
//! (`allow-reinitialize`) that is the only way past it.

use k8s_openapi::apimachinery::pkg::apis::meta::v1::Condition;

use kopiur_api::repository::RepositoryRoute;

use crate::consts::{
    BACKEND_REACHABLE_CONDITION, REPOSITORY_BOOTSTRAPPED_CONDITION, REPOSITORY_VANISHED_REASON,
};

/// **Part A — the data-safety invariant.** WHY a bootstrap may (or may not)
/// create a kopia repository at the backend.
///
/// kopiur auto-creates a kopia repository ONLY on the very first bootstrap. Once
/// a repository has reached `Ready` it carries a pinned `status.uniqueId`
/// forever, so a later connect failure (a wiped or unreachable backend) must
/// NEVER be "fixed" by silently creating a fresh empty repository over it — that
/// destroys restorability. Re-creation of a once-good repository is a deliberate
/// human action, spelled
/// [`kopiur_api::consts::ALLOW_REINITIALIZE_ANNOTATION`].
///
/// The typed replacement for the old fused `spec_enabled && unique_id.is_none()`
/// bool (issue #435). The bool answered "may I create?" but threw away the
/// reason, so the mover could only ever say "set `spec.create.enabled: true`" —
/// wrong, and actively misleading, for the user whose bucket was deleted after
/// the repository had been `Ready` with `create.enabled: true` all along.
///
/// **This enum is not, on its own, a create permission.** It knows nothing about
/// the phase, and `Allowed { via_reinit_ack: true }` on a `Ready` repository must
/// NOT create (review C1 — a standing ack would otherwise let an ordinary health
/// probe re-create a wiped backend and freeze the old id). Every create decision
/// goes through [`effective_create`], which folds in `reinit_requested`. There is
/// deliberately no `pub` helper that answers "may create?" without the phase.
///
/// Exhaustive on purpose: every create site matches it, so a new blocking reason
/// cannot be added without every message deciding what to say.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CreateGate {
    /// Create is permitted: the spec opted in AND either this repository was
    /// never bootstrapped, or a valid re-initialize ack is present.
    Allowed {
        /// `true` when the ONLY reason this is allowed is a valid
        /// [`kopiur_api::consts::ALLOW_REINITIALIZE_ANNOTATION`] matching the
        /// pinned `status.uniqueId` — i.e. the human asked for a deliberate
        /// re-initialize of a wiped backend. Drives the "treat this one pass as
        /// a first bootstrap" behavior (strict, non-probe launch; fresh seed).
        via_reinit_ack: bool,
    },
    /// `spec.create.enabled` is false. `also_pinned` records that the once-Ready
    /// pin ALSO blocks, so the message can name both fixes at once instead of
    /// handing the user a two-step diagnosis (enable create, hit the pin, ack).
    DisabledBySpec {
        /// A `status.uniqueId` is pinned too, with no valid ack.
        also_pinned: bool,
    },
    /// The spec opted in, but this repository has been `Ready` before (a pinned
    /// `status.uniqueId`) and no valid ack is present. The load-bearing
    /// data-safety invariant: never silently create an empty repository over a
    /// wiped one.
    PinnedOnceReady,
    /// The repository is behind a kopia server, where a client cannot create
    /// anything. Whether the spec, a pin or an ack would allow it does not matter:
    /// no connect failure may ever lead to a create there.
    Unsupported,
}

/// The create decision a launch actually applies: whether `create` may be
/// attempted on THIS pass, and — when it may not — the reason to hand the mover.
///
/// The two travel together on purpose. Deriving them separately is what produced
/// the review's C1: `create_enabled` was read straight off [`CreateGate`], which
/// says nothing about the phase, so a `Ready` repository carrying a standing
/// valid ack shipped `auto_create: true` on its ordinary health probe. A probe is
/// still a real bootstrap in the mover (`probe_only` gates only the catalog
/// listing), so a wipe under that ack would have been silently re-created — and
/// because a probe never rebinds identity, `status.uniqueId` would keep naming
/// the destroyed repository, leaving the ack valid and the repository armed to do
/// it again forever.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct EffectiveCreate {
    /// May this launch create a repository at the backend?
    pub allowed: bool,
    /// Why not, when `allowed` is false — carried to the mover as
    /// [`kopiur_mover::workspec::CreateBlock`] so its decline message is
    /// accurate. `None` when `allowed` is true, and behind a kopia server, where
    /// the mover has no create to decline.
    pub block: Option<kopiur_mover::workspec::CreateBlock>,
    /// `allowed` holds ONLY because of a valid, armed `allow-reinitialize` ack
    /// (never on a first bootstrap). Carried to the mover as
    /// [`kopiur_mover::workspec::BootstrapRepositoryOp::create_via_reinit_ack`]
    /// and into [`kopiur_mover::bootstrap::CreateGrant::ReinitAck`], which
    /// narrows the create arm to a `NotFound` whose stderr proves the storage
    /// holds no repository — a plain `NotFound` (unbound mount, wrong prefix)
    /// under an ack declines instead of creating (review wave 2, finding 1b).
    /// `false` whenever `allowed` is false.
    pub via_reinit_ack: bool,
}

impl EffectiveCreate {
    /// The typed create permission the mover-side gate consumes. Total over the
    /// two booleans this struct carries, so a caller cannot hand the gate a
    /// `via_reinit_ack` create that was never allowed.
    pub fn grant(self) -> kopiur_mover::bootstrap::CreateGrant {
        kopiur_mover::bootstrap::CreateGrant::from_flags(self.allowed, self.via_reinit_ack)
    }
}

/// Resolve [`EffectiveCreate`] from the gate and the phase-gated
/// `reinit_requested` (`phase != Ready && Allowed { via_reinit_ack: true }`).
///
/// The ONE place the controller→mover mapping lives, so the work-spec builders
/// and the in-process bare-path connect arm can never disagree about either half
/// of the decision. Exhaustive over [`CreateGate`].
///
/// The load-bearing arm is `Allowed { via_reinit_ack: true }` with
/// `reinit_requested == false` — a healthy repository whose owner left the ack in
/// their GitOps manifest. That must behave exactly like `PinnedOnceReady`: no
/// create, and if the backend has just vanished, the re-initialize hint. The ack
/// only becomes a create permission once the repository has actually left
/// `Ready`, which under the default `onFailure: Degrade` is one probe failure
/// away and under `Alert` never happens at all — the Alert contract ("never
/// auto-recreates, whatever else is true") therefore survives a standing ack.
///
/// ```
/// use kopiur_controller::health::{create_gate, effective_create};
///
/// // First bootstrap, opted in: create.
/// let first = create_gate(true, None, None);
/// assert!(effective_create(first, false).allowed);
///
/// // Once-Ready (pinned uniqueId), no ack: NEVER create. The data-safety
/// // invariant, and it does not care what the phase says.
/// let pinned = create_gate(true, Some("abc123"), None);
/// assert!(!effective_create(pinned, false).allowed);
/// assert!(!effective_create(pinned, true).allowed);
///
/// // Not opted in: never create.
/// assert!(!effective_create(create_gate(false, None, None), false).allowed);
///
/// // Acked THIS pinned id — and the phase is what decides. Dormant while the
/// // repository is healthy; a permission only once it has left `Ready`.
/// let acked = create_gate(true, Some("abc123"), Some("abc123"));
/// assert!(!effective_create(acked, false).allowed); // Ready: a no-op
/// assert!(effective_create(acked, true).allowed);   // Failed/Degraded: re-initialize
/// ```
pub fn effective_create(gate: CreateGate, reinit_requested: bool) -> EffectiveCreate {
    use kopiur_mover::workspec::CreateBlock;
    let allow = |allowed: bool, block: Option<CreateBlock>| EffectiveCreate {
        allowed,
        block,
        via_reinit_ack: false,
    };
    match gate {
        CreateGate::Allowed {
            via_reinit_ack: false,
        } => allow(true, None),
        CreateGate::Allowed {
            via_reinit_ack: true,
        } => {
            if reinit_requested {
                EffectiveCreate {
                    allowed: true,
                    block: None,
                    via_reinit_ack: true,
                }
            } else {
                // Ready + a standing valid ack: dormant, not armed.
                allow(
                    false,
                    Some(CreateBlock::OnceReadyPinned {
                        also_spec_disabled: false,
                    }),
                )
            }
        }
        CreateGate::DisabledBySpec { also_pinned: false } => {
            allow(false, Some(CreateBlock::SpecDisabled))
        }
        // Both block: the mover names both fixes in one message rather than
        // sending the user round the loop twice.
        CreateGate::DisabledBySpec { also_pinned: true } => allow(
            false,
            Some(CreateBlock::OnceReadyPinned {
                also_spec_disabled: true,
            }),
        ),
        CreateGate::PinnedOnceReady => allow(
            false,
            Some(CreateBlock::OnceReadyPinned {
                also_spec_disabled: false,
            }),
        ),
        CreateGate::Unsupported => allow(false, None),
    }
}

/// [`create_gate`] for the repository `route` reaches: the answers of the spec, the
/// pin and the ack count only where kopia opens the storage itself.
pub fn create_gate_for(
    route: &RepositoryRoute,
    spec_create_enabled: bool,
    unique_id: Option<&str>,
    reinit_ack: Option<&str>,
) -> CreateGate {
    match route {
        RepositoryRoute::Direct(_) => create_gate(spec_create_enabled, unique_id, reinit_ack),
        RepositoryRoute::Server(_) => CreateGate::Unsupported,
    }
}

/// Decide [`CreateGate`] from the spec flag, the pinned `status.uniqueId`, and
/// the raw [`kopiur_api::consts::ALLOW_REINITIALIZE_ANNOTATION`] value.
///
/// An ack is VALID only when it equals the pinned id and both are non-empty; an
/// ack with no pin is inert (there is nothing to re-initialize), and an ack that
/// no longer matches the pin — the state the annotation lands in the instant a
/// successful re-init mints a new id — is inert too. That is what makes the ack
/// self-expiring and safe to leave in a GitOps manifest.
///
/// The pin is checked BEFORE the spec flag reports on its own: when both block,
/// the answer is `DisabledBySpec { also_pinned: true }`, never a bare
/// `DisabledBySpec`.
pub fn create_gate(
    spec_create_enabled: bool,
    unique_id: Option<&str>,
    reinit_ack: Option<&str>,
) -> CreateGate {
    let pinned = unique_id.filter(|id| !id.is_empty());
    let ack_valid = match (pinned, reinit_ack.filter(|a| !a.is_empty())) {
        (Some(id), Some(ack)) => id == ack,
        _ => false,
    };
    match (spec_create_enabled, pinned, ack_valid) {
        (false, pinned, _) => CreateGate::DisabledBySpec {
            also_pinned: pinned.is_some(),
        },
        (true, None, _) => CreateGate::Allowed {
            via_reinit_ack: false,
        },
        (true, Some(_), true) => CreateGate::Allowed {
            via_reinit_ack: true,
        },
        (true, Some(_), false) => CreateGate::PinnedOnceReady,
    }
}

/// The in-process bare-path twin of the mover's `bootstrap_declined` #435 arm:
/// turn a failed in-process connect into a
/// [`crate::io::BootstrapFailure::RepositoryReinitializeBlocked`], or `None` when
/// this failure is not that case and the caller should keep its ordinary
/// kopia-class handling.
///
/// The in-process connect path (a bare `backend.filesystem` repository, which
/// needs no mover Job) never reaches `bootstrap_declined`, so without this it
/// would report a bare `NotFound` — the #435 bug, one layer down.
///
/// `block` is [`EffectiveCreate::block`] — the phase-gated decision, not the raw
/// gate — so a `Ready` repository carrying a standing valid ack reports the
/// re-initialize hint here exactly as it does on the Job path.
///
/// Both guards matter:
/// * only [`kopiur_mover::workspec::CreateBlock::OnceReadyPinned`] qualifies —
///   a spec opt-out on a never-bootstrapped repository is the *other* sentinel,
///   and create being ALLOWED means there is no decline to explain;
/// * a `NotFound` counts only when kopia's stderr says the storage holds no
///   repository ([`kopiur_kopia::notfound_is_uninitialized`]) — the same test
///   the mover applies. A missing mount or a wrong `path` is also `NotFound`,
///   and reporting *that* as a vanished repository would hand the user an
///   annotate command that destroys nothing and fixes nothing.
///
/// The message comes from [`kopiur_mover::bootstrap::reinitialize_blocked_message`],
/// the single producer shared with the Job path — a byte of drift between the two
/// would turn every alternating reconcile into a real status write.
pub fn inprocess_reinitialize_block(
    block: Option<kopiur_mover::workspec::CreateBlock>,
    err: &kopiur_kopia::KopiaError,
    kind: &str,
    name: &str,
    namespace: Option<&str>,
    pinned_unique_id: Option<&str>,
) -> Option<crate::io::BootstrapFailure> {
    let also_spec_disabled = match block? {
        kopiur_mover::workspec::CreateBlock::OnceReadyPinned { also_spec_disabled } => {
            also_spec_disabled
        }
        kopiur_mover::workspec::CreateBlock::SpecDisabled => return None,
    };
    if err.class() != kopiur_kopia::KopiaErrorClass::NotFound
        || !err
            .stderr_tail()
            .is_some_and(kopiur_kopia::notfound_is_uninitialized)
    {
        return None;
    }
    Some(crate::io::BootstrapFailure::RepositoryReinitializeBlocked {
        message: kopiur_mover::bootstrap::reinitialize_blocked_message(
            kind,
            name,
            namespace,
            pinned_unique_id?,
            also_spec_disabled,
        ),
    })
}

/// Whether this pass should REPORT a mismatched `allow-reinitialize` ack
/// (the `InvalidReinitializeAck` Warning).
///
/// `reinit_ack_mismatched` alone is not the answer, and the difference is the
/// review's I2. The instant a successful re-initialize mints a new `uniqueId`,
/// the ack the user applied — and quite reasonably left in their GitOps
/// manifest — stops matching the pin. Reporting that on the now-`Ready`
/// repository turns the reward for doing exactly the right thing into a
/// permanent Warning, which contradicts the annotation's whole self-expiring,
/// safe-to-leave-in-Git contract.
///
/// So a stale ack on a `Ready` repository is inert AND silent. It becomes worth
/// reporting again only once the repository has left `Ready` — the only state in
/// which an ack could do anything, and the state in which a user is actually
/// looking.
pub fn report_reinit_ack_mismatch(
    phase_is_ready: bool,
    unique_id: Option<&str>,
    reinit_ack: Option<&str>,
) -> bool {
    !phase_is_ready && reinit_ack_mismatched(unique_id, reinit_ack)
}

/// Whether a `reinitialize` ack is PRESENT on the object but does not match the
/// pinned `status.uniqueId` — the fail-safe "ignored, and the user should be
/// told" case. `false` when there is no ack, no pin, or the ack is valid.
pub fn reinit_ack_mismatched(unique_id: Option<&str>, reinit_ack: Option<&str>) -> bool {
    match (
        unique_id.filter(|id| !id.is_empty()),
        reinit_ack.filter(|a| !a.is_empty()),
    ) {
        (Some(id), Some(ack)) => id != ack,
        _ => false,
    }
}

/// Whether a VALID `allow-reinitialize` ack may act on THIS pass, judged from the
/// repository's current parked verdict (review wave 2, finding 1a).
///
/// A valid ack plus `phase != Ready` used to be the whole test, and that is one
/// lock too few. The annotation is documented as safe to leave in a GitOps
/// manifest, so it routinely outlives the wipe it acknowledged — and "not
/// `Ready`" is true of EVERY excursion: a credential rotation gone wrong, a
/// transient outage, an unbound NFS mount, a recreated-but-empty bucket. With
/// the mover's `auto_create` taking the `Create` arm on any `NotFound`, an ack
/// left in Git would silently re-initialize and re-pin over any of those. So the
/// ack is a permission ONLY while kopiur has already OBSERVED "backend reachable,
/// repository absent" for the pinned id, which is exactly one of two verdicts:
///
/// * the terminal park — `Ready`/`Bootstrapped` reason
///   [`crate::consts::REPOSITORY_REINITIALIZE_BLOCKED_REASON`];
/// * the breaker's — `BackendReachable` reason [`REPOSITORY_VANISHED_REASON`],
///   the `Degraded` step under `onFailure: Degrade` before the park.
///
/// Anything else (an unreachable backend, a wrong password, a deadline, or no
/// verdict at all) leaves the ack DORMANT and names the verdict that keeps it so.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ReinitAckArming {
    /// kopiur has observed the wiped-repository verdict for this pin: a valid
    /// ack re-initializes on the next pass off `Ready`.
    Armed,
    /// The current verdict is not that one. `reason` is what the `Ready`
    /// condition says (or `"none"` when it says nothing yet), for the Warning
    /// that tells the user why their annotation did nothing.
    Dormant {
        /// The `Ready` condition's reason, or `"none"`.
        reason: String,
    },
}

/// Classify the repository's current conditions for the re-initialize ack. Pure.
pub fn reinit_ack_arming(conditions: &[Condition]) -> ReinitAckArming {
    let reason_of = |type_: &str| {
        conditions
            .iter()
            .find(|c| c.type_ == type_)
            .map(|c| c.reason.as_str())
    };
    let blocked = |type_: &str| {
        reason_of(type_) == Some(crate::consts::REPOSITORY_REINITIALIZE_BLOCKED_REASON)
    };
    if blocked(crate::consts::READY_CONDITION)
        || blocked(REPOSITORY_BOOTSTRAPPED_CONDITION)
        || reason_of(BACKEND_REACHABLE_CONDITION) == Some(REPOSITORY_VANISHED_REASON)
    {
        return ReinitAckArming::Armed;
    }
    ReinitAckArming::Dormant {
        reason: reason_of(crate::consts::READY_CONDITION)
            .filter(|r| !r.is_empty())
            .unwrap_or("none")
            .to_string(),
    }
}

/// "The human asked for a deliberate re-initialize, this repository is not
/// currently healthy, AND kopiur has already seen the backend empty for this
/// pin." The single predicate every gate site computes `reinit_requested` from,
/// so the two locks — phase and verdict — can never be applied at one site and
/// forgotten at another. Pure.
///
/// `ack_valid` is `valid_reinit_ack(..).is_some()` — the ack equals the pinned
/// `status.uniqueId`. The `!phase_is_ready` half is the review's C1 (a standing
/// ack on a healthy repository must never arm a probe); the arming half is wave
/// 2's finding 1a.
pub fn reinit_requested(phase_is_ready: bool, ack_valid: bool, arming: &ReinitAckArming) -> bool {
    !phase_is_ready
        && ack_valid
        && match arming {
            ReinitAckArming::Armed => true,
            ReinitAckArming::Dormant { .. } => false,
        }
}

/// Whether this pass should REPORT a valid-but-dormant ack (the
/// `ReinitializeAckDormant` Warning): the ack matches the pin, the repository is
/// off `Ready`, and the verdict is not the wiped-repository one. Returns the
/// verdict reason to name. Pure.
pub fn report_reinit_ack_dormant(
    phase_is_ready: bool,
    unique_id: Option<&str>,
    reinit_ack: Option<&str>,
    arming: &ReinitAckArming,
) -> Option<String> {
    let ack_valid = match (
        unique_id.filter(|id| !id.is_empty()),
        reinit_ack.filter(|a| !a.is_empty()),
    ) {
        (Some(id), Some(ack)) => id == ack,
        _ => false,
    };
    if phase_is_ready || !ack_valid {
        return None;
    }
    match arming {
        ReinitAckArming::Armed => None,
        ReinitAckArming::Dormant { reason } => Some(reason.clone()),
    }
}
