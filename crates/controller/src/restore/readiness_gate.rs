//! The repository readiness gate a restore passes before launching work, and the
//! wait anchor its deadline counts from.

use super::*;

/// Where the repository-readiness gate leaves a restore on this pass — a
/// TRI-STATE, because "the repository is not Ready" and "kopiur cannot tell
/// whether it is Ready" are different answers with different consequences for
/// the `waitTimeout` window (issue #393).
///
/// [`Self::Held`] and [`Self::Undetermined`] both park and both requeue; they
/// are separate variants because they are separate *facts*, written with
/// different reasons, and only one of them is a verified statement about a
/// repository. Both stop the reconcile BEFORE [`ensure_wait_anchor`], so
/// neither opens the window.
///
/// [`WaitWindow`] deliberately gains no variant for this: a parked restore never
/// reaches the window machinery at all, so there is no third window state to
/// model — the window is simply not open yet.
///
/// **Match this enum EXHAUSTIVELY.** Never `matches!(…)` it and never add a
/// `_ =>` arm — a fourth outcome must force its caller to decide, at compile
/// time, whether it proceeds or parks. COMPILER-ONLY guard: `cargo xtask
/// check-phases` scans only the `*Phase` enums in `kopiur-api`.
pub(super) enum RepositoryGate<'a> {
    /// The gate does not hold this restore: reconcile continues (and the
    /// `waitTimeout` window may open).
    ///
    /// It carries **the `Restore` the rest of the pass must use** — borrowed
    /// unchanged in the ordinary case, and an owned copy holding the cleared
    /// conditions when this pass cleared a stale `ReferentAvailable=False`
    /// ([`restore_with_conditions`]). Returning the object rather than a
    /// "…and also remember to apply this" side value is deliberate: the caller
    /// cannot obtain a `&Restore` to continue with WITHOUT taking the carried
    /// one, so the clear cannot be silently dropped by a later edit. Dropping it
    /// would let the unconditional downstream gate parks re-write the stale
    /// `False` and alternate two writes forever — see [`restore_with_conditions`].
    ///
    /// [`CarriedRestore`], not `Cow<Restore>`: a `Cow`'s owned variant is stored
    /// inline, and `Restore` is large enough that it would bloat every value of
    /// this enum past `clippy::large_enum_variant` (denied workspace-wide) while
    /// the sibling variants are one `Action` each. `CarriedRestore` boxes only
    /// its owned arm, so this stays pointer-sized AND the borrowed path keeps
    /// costing nothing.
    ///
    /// The second field is set only for a LAUNCHED populator whose repository
    /// is verified suspended or not `Ready`: the fan-out then holds every claim
    /// still awaiting its first launch.
    Proceed(CarriedRestore<'a>, Option<Box<RepositoryHold>>),
    /// VERIFIED not ready: the repository object exists and its phase is not
    /// `Ready` (the backend is unreachable). Park + requeue.
    Held(Action),
    /// UNDETERMINED: an object the readiness check needs does not exist — the
    /// `Repository`/`ClusterRepository` itself, or the `fromPolicy`
    /// `SnapshotPolicy` its ref is derived from. Park + requeue; nothing is
    /// claimed about the backend.
    Undetermined(Action),
}

/// The Restore peer of the Snapshot reconciler's repository-readiness gate: hold a
/// not-yet-launched restore in `Pending` (`Ready=False`/`RepositoryNotReady`,
/// non-terminal) while its repository is not `Ready` — or `Ready=False`/
/// `RepositorySuspended` while it is `spec.suspend: true` (#689) — and requeue on
/// the same 15s cadence. Returns a [`RepositoryGate`] the caller matches
/// exhaustively.
///
/// Two semantic notes, both deliberate:
/// - **`spec.mode: ReadOnly` is a different axis.** The Snapshot reconciler's mode
///   gate refuses backups on a read-only repository and explicitly says "Restores
///   remain allowed (the Restore reconciler does not gate on mode)" — that stays
///   true; a read-only repo serves restores. Readiness (`status.phase == Ready`)
///   is REACHABILITY: an unreachable backend fails restores exactly like backups,
///   hence this gate.
/// - **`waitTimeout` interaction.** Clearing this gate is what OPENS the wait window
///   ([`ensure_wait_anchor`], #380): time parked here does NOT consume it, and the
///   window is both opened and evaluated only against a Ready repository. Once open
///   it is an ABSOLUTE deadline anchored at `status.waitStartedAt` (see
///   `resolve_snapshot` — spec'd so the in-Job wait is stable across pod retries), so
///   a repository outage BEFORE the window opens can never fail a restore — or fake
///   a `Continue` empty-volume outcome — by silently burning the window while the
///   backend is down. A deliberate SUSPENSION after it opened is excluded too
///   (PR #706 review): [`settle_wait_pause`] stamps `status.waitPausedAt` and, on
///   resume, moves every still-waiting anchor forward by the paused interval.
///
/// **Tri-state (issue #393).** "Ready", "not Ready" and "cannot tell" are three
/// answers, and the gate used to give two: every cannot-tell shape fell through
/// as if the repository had been verified, so `ensure_wait_anchor` stamped the
/// window against nothing. Now a MISSING referent — the `Repository` object
/// itself, or the `fromPolicy` `SnapshotPolicy` its ref derives from — parks as
/// [`RepositoryGate::Undetermined`] with its own reason, no anchor stamped. Two
/// cannot-tell shapes still deliberately proceed: a `snapshotRef` whose
/// `Snapshot` row does not exist yet (that IS what the window waits for, and
/// `onMissingSnapshot: Fail` must be able to fire for a typo'd ref) and a
/// referent that exists but derives no single repository (a spec bug for
/// downstream validation to fail closed on). See [`RepoRefLookup`].
///
/// **Wake-up contract.** The `Repository`/`ClusterRepository` → `Restore` watches
/// cover only an explicit `spec.repository` (`watch::repository_to_restores`);
/// there is NO `SnapshotPolicy` → `Restore` watch. An `Undetermined` park
/// therefore un-parks on its own 15s requeue, not on an event — which is why
/// every `Undetermined` arm must return a requeue. (Adding the missing watch is
/// a possible follow-up; the requeue is correct either way.)
///
/// Only a restore that has NOT launched its mover Job is gated
/// ([`restore_awaiting_launch`]); a `Restoring` restore's live Job is tracked to
/// terminal, never re-gated, mirroring the Snapshot reconciler's ordering. (Narrow
/// crash window: a Job created moments before the controller died — before the
/// `Restoring` patch landed — is re-gated as `Pending`/`Resolving`; harmless, the
/// Job runs to terminal on its own and is observed once the gate opens.)
///
/// **A launched populator is the exception (PR #706 review).** Its aggregate
/// phase leaves `Pending` as soon as ANY claim launches, yet every NEW claimant
/// launches its own mover afterwards. So for a populator the gate still reads the
/// repository's availability past launch: it never parks the Restore, but a
/// verified suspension is handed to the fan-out ([`RepositoryGate::Proceed`]),
/// which holds each claim still awaiting its first launch
/// ([`claim_awaiting_launch`]) while in-flight claims run on.
pub(super) async fn gate_on_repository_readiness<'a>(
    ctx: &Context,
    restore: &'a Restore,
    api: &Api<Restore>,
    namespace: &str,
    name: &str,
    // Whether this restore fills volumes through the populator handshake: the
    // one shape whose claims launch movers AFTER the Restore-level gate.
    serves_claims: bool,
) -> Result<RepositoryGate<'a>> {
    let awaiting = gate_awaits_launch(restore.status.as_ref(), serves_claims);
    // A launched DIRECT restore's live Job is tracked to terminal and never
    // re-gated. A launched POPULATOR still reads its repository's availability
    // (PR #706 review): its NEW claims each launch their own mover, and a
    // suspension must hold those — and pause any claim's open wait window.
    if !awaiting && !serves_claims {
        return proceed_past_gate(CarriedRestore::Unchanged(restore), api, name, None).await;
    }
    let (rref, base_ns) = match restore_repository_ref(ctx, restore, namespace).await? {
        RepoRefLookup::Derived(rref, base_ns) => (rref, base_ns),
        // Both cannot-determine shapes that must NOT park — see the fn doc.
        RepoRefLookup::SnapshotRowMissing | RepoRefLookup::NotDerivable => {
            return proceed_past_gate(CarriedRestore::Unchanged(restore), api, name, None).await;
        }
        // A launched populator is never re-parked on a missing referent: its
        // claims' own resolution reports that, per claim.
        RepoRefLookup::ReferentMissing { .. } if !awaiting => {
            return proceed_past_gate(CarriedRestore::Unchanged(restore), api, name, None).await;
        }
        RepoRefLookup::ReferentMissing {
            kind,
            namespace: referent_ns,
            name: referent,
        } => {
            return park_on_missing_referent(
                ctx,
                restore,
                api,
                name,
                kind,
                referent_ns.as_deref(),
                &referent,
            )
            .await;
        }
    };
    let availability = match io::repository_availability_cached(ctx, &rref, &base_ns).await {
        Ok(availability) => availability,
        // A launched populator with a vanished repository object: nothing to
        // hold here — its in-flight claims are tracked as before.
        Err(Error::MissingDependency(_)) if !awaiting => {
            return proceed_past_gate(CarriedRestore::Unchanged(restore), api, name, None).await;
        }
        // The repository OBJECT is missing (not merely unreachable): the readiness
        // check answered nothing, so this is UNDETERMINED, not "proceed". Pre-#393
        // it fell through here and the wait window opened against an unverified
        // repository (#393).
        Err(Error::MissingDependency(_)) => {
            return park_on_missing_referent(
                ctx,
                restore,
                api,
                name,
                rref.kind.kind_str(),
                repository_referent_namespace(&rref, &base_ns),
                &rref.name,
            )
            .await;
        }
        Err(e) => return Err(e),
    };
    // Pause/resume the `waitTimeout` window(s) on a VERIFIED suspension
    // transition (PR #706 review) — before any park or proceed builds on it.
    let carried = settle_wait_pause(restore, api, name, availability).await?;
    if !awaiting {
        let hold = repository_hold(availability, rref, base_ns);
        return proceed_past_gate(carried, api, name, hold).await;
    }
    match repository_restore_hold(availability, &rref, &base_ns) {
        None => proceed_past_gate(carried, api, name, None).await,
        Some((reason, message)) => {
            let restore = carried.get();
            // patch-if-changed for byte-stability: the parked status is identical
            // across the 15s requeues, so a re-park is a server-side no-op — no
            // watch event, no self-trigger (the reconcile hot-loop rule).
            let current = serde_json::to_value(&restore.status).ok();
            // The repository object EXISTS, so any `ReferentAvailable=False` from
            // an earlier park is stale — clear it in this same patch rather than a
            // second conditions write (a merge patch replaces the whole array).
            let conditions = cleared_referent_conditions(restore)
                .unwrap_or_else(|| existing_conditions(restore));
            io::patch_status_if_changed(
                api,
                name,
                current.as_ref(),
                restore_ready_status_on(
                    restore,
                    &conditions,
                    RestorePhase::Pending,
                    reason,
                    &message,
                ),
            )
            .await?;
            Ok(RepositoryGate::Held(Action::requeue(
                std::time::Duration::from_secs(15),
            )))
        }
    }
}

/// What a launched populator's pass holds its unlaunched claims behind, or
/// `None` when the repository is available. Exhaustive over
/// [`io::RepositoryAvailability`].
///
/// A not-Ready repository holds too (#813). It used to step aside here on the
/// assumption that "the claim's own resolution waits on it"; resolution in fact
/// succeeds from the in-cluster catalog, so the claim launched a mover that
/// failed at connect.
pub(super) fn repository_hold(
    availability: io::RepositoryAvailability,
    rref: RepositoryRef,
    base_ns: String,
) -> Option<Box<RepositoryHold>> {
    match availability {
        io::RepositoryAvailability::Available => None,
        io::RepositoryAvailability::Suspended => {
            Some(Box::new(RepositoryHold::Suspended { rref, base_ns }))
        }
        io::RepositoryAvailability::NotReady => {
            Some(Box::new(RepositoryHold::NotReady { rref, base_ns }))
        }
    }
}

/// Apply [`wait_pause_patch`] for this pass's VERIFIED availability and return
/// the `Restore` the pass continues with — the original when nothing was
/// written, a copy mirroring the write when something was (so the downstream
/// parks and the fan-out's per-claim records build on the shifted anchors, not
/// the reconcile-start ones).
///
/// A not-Ready repository pauses the window exactly as a suspended one does
/// (#813): nothing waiting to launch can make progress during an outage, so
/// the outage must not spend the window and let `onMissingSnapshot: Continue`
/// hand out an empty volume.
pub(super) async fn settle_wait_pause<'a>(
    restore: &'a Restore,
    api: &Api<Restore>,
    name: &str,
    availability: io::RepositoryAvailability,
) -> Result<CarriedRestore<'a>> {
    let paused = match availability {
        io::RepositoryAvailability::Available => false,
        io::RepositoryAvailability::Suspended | io::RepositoryAvailability::NotReady => true,
    };
    match wait_pause_patch(restore.status.as_ref(), paused, chrono::Utc::now()) {
        None => Ok(CarriedRestore::Unchanged(restore)),
        Some(patch) => {
            io::patch_status(api, name, patch.clone()).await?;
            Ok(CarriedRestore::Cleared(Box::new(
                restore_with_status_patch(restore, &patch),
            )))
        }
    }
}

/// The namespace a missing repository referent was looked up in — `None` for a
/// `ClusterRepository`, which is cluster-scoped and whose message must not
/// invent one.
pub(super) fn repository_referent_namespace<'a>(
    rref: &'a RepositoryRef,
    base_ns: &'a str,
) -> Option<&'a str> {
    match rref.kind {
        kopiur_api::common::RepositoryKind::Repository => {
            Some(rref.namespace.as_deref().unwrap_or(base_ns))
        }
        kopiur_api::common::RepositoryKind::ClusterRepository => None,
    }
}

/// Leave the gate open, clearing a stale
/// [`crate::consts::RESTORE_REFERENT_AVAILABLE_CONDITION`]
/// `= False` from an earlier park first.
///
/// The clear is guarded on the condition actually being present-and-not-True, so
/// the overwhelmingly common path (no such condition was ever written) costs
/// nothing and the healthy wire never grows the condition. Without it the
/// registry row — which is deliberately age-independent — would keep reporting a
/// restore that proceeded hours ago as blocked.
///
/// The cleared array is not just written to the server: the returned
/// [`RepositoryGate::Proceed`] carries a `Restore` holding it, which is the
/// object the rest of the pass must build on. The downstream gate parks rebuild
/// `conditions` from the `Restore` they are handed and patch it
/// UNCONDITIONALLY, so continuing from the reconcile-start copy would re-write
/// the `False` this just cleared — see [`restore_with_conditions`] for the write
/// loop that prevents. Nothing was cleared ⇒ the original is borrowed, no clone.
async fn proceed_past_gate<'a>(
    carried: CarriedRestore<'a>,
    api: &Api<Restore>,
    name: &str,
    hold: Option<Box<RepositoryHold>>,
) -> Result<RepositoryGate<'a>> {
    let cleared = cleared_referent_conditions(carried.get());
    if let Some(conditions) = &cleared {
        io::patch_status(api, name, serde_json::json!({ "conditions": conditions })).await?;
    }
    // One construction site, pure and total: a cleared pass CANNOT continue from
    // the stale object, because that combination is unwritable here.
    Ok(RepositoryGate::Proceed(
        carried.with_conditions(cleared.as_deref()),
        hold,
    ))
}

/// Park a restore whose repository referent does not exist (issue #393):
/// `Pending` + the [`kopiur_api::gates::RESTORE_REFERENT_MISSING_GATE`] condition,
/// requeue 15s, and NO wait anchor — the caller returns before
/// [`ensure_wait_anchor`].
///
/// The Warning Event fires only on the park TRANSITION, gated by the same
/// status-changed check as the patch: the park re-patches a byte-identical
/// status every 15s (a server-side no-op), and Eventing that would be a
/// once-per-requeue spam. It compensates for what the pre-#393 fall-through
/// produced downstream — a `MissingDependency` error that `error_policy_for`
/// counted and Evented — which a clean park would otherwise silently remove.
async fn park_on_missing_referent(
    ctx: &Context,
    restore: &Restore,
    api: &Api<Restore>,
    name: &str,
    kind: &str,
    referent_namespace: Option<&str>,
    referent: &str,
) -> Result<RepositoryGate<'static>> {
    let msg = referent_missing_restore_message(kind, referent_namespace, referent);
    let conditions = io::upsert_gate(
        &existing_conditions(restore),
        &kopiur_api::gates::RESTORE_REFERENT_MISSING_GATE,
        &msg,
        restore.metadata.generation,
    );
    let current = serde_json::to_value(&restore.status).ok();
    let changed = io::patch_status_if_changed(
        api,
        name,
        current.as_ref(),
        restore_ready_status_on(
            restore,
            &conditions,
            RestorePhase::Pending,
            crate::consts::RESTORE_REFERENT_MISSING_REASON,
            &msg,
        ),
    )
    .await?;
    if changed {
        io::publish_warning_event(
            ctx,
            restore,
            crate::consts::RESTORE_REFERENT_MISSING_REASON,
            crate::consts::CREATE_RESTORE_REFERENT_ACTION,
            &msg,
        )
        .await;
    }
    Ok(RepositoryGate::Undetermined(Action::requeue(
        std::time::Duration::from_secs(15),
    )))
}

/// Open the `waitTimeout` window if it is not open yet, and return where it stands for
/// THIS pass (#380).
///
/// The window is stamped ONCE, into `status.waitStartedAt`, on the first pass that gets
/// PAST [`gate_on_repository_readiness`] **and** — for a `target.populator` — has a PVC
/// claiming this Restore (`consumer`). "Past the gate" is what the code enforces, and it is
/// still slightly weaker than "the repository is Ready", but the gap is now deliberate and
/// narrow (#393). The gate no longer lets a MISSING referent through: a `Repository`
/// object that does not exist, or a `fromPolicy` `SnapshotPolicy` that does not exist,
/// parks as [`RepositoryGate::Undetermined`] and never reaches this function.
///
/// What still gets past the gate unverified, on purpose:
/// - a restore whose mover Job is already live or settled ([`restore_awaiting_launch`]) —
///   a live Job keeps the deadline it was dispatched with;
/// - a `snapshotRef` whose `Snapshot` ROW does not exist yet — that row is exactly what
///   the window is waiting for, and parking instead would prevent `onMissingSnapshot:
///   Fail` from ever firing for a typo'd ref;
/// - a referent that exists but derives no single repository (a spec bug, failed closed
///   downstream by `resolve_restore_repository`).
///
/// The ordering still guarantees the thing that matters, and now guarantees it for the
/// slow-arriving-referent case too: a restore parked waiting for its backend — or for the
/// object that names it — never opens a window.
///
/// Both halves of the condition are about a restore that cannot yet do anything measuring
/// a window it will need later:
/// - **Repository readiness.** A `Restore` applied by GitOps alongside its `Repository`
///   sits on the gate until the backend comes up. Anchored at creation, an outage longer
///   than `waitTimeout` means the first pass that reaches resolution already finds the
///   window closed and applies `onMissingSnapshot` — for `fromPolicy` that defaults to
///   `Continue`, i.e. an EMPTY volume.
/// - **A claiming PVC** — for a `target.populator`, which is why this function is
///   DirectTarget-only (wave 2, finding 4): a populator's window is per claim and lives
///   in each claim's own record (`claim_wait_window`), opened on that claim's first pass.
///   Stamping the Restore-level anchor for the populator too made every LATER sibling's
///   first pass measure from the first claimant's anchor, on the very pass that pins the
///   missing-snapshot decision.
///
/// Returns the *effective* window rather than relying on the caller re-reading the CR: on
/// the pass that opens it the stamp is not on the `restore` we were handed, and that is
/// precisely the pass that must not fall back to the creation timestamp.
///
/// Writes NOTHING but `waitStartedAt`: the conditions array is replaced wholesale by a
/// merge patch, so a second conditions writer in one reconcile would erase the first.
///
/// No window configured ⇒ no anchor stamped: the value is only ever read through
/// `waitTimeout`, so a `Restore` without one carries no `status.waitStartedAt` at all.
pub(super) async fn ensure_wait_anchor(
    restore: &Restore,
    api: &Api<Restore>,
    namespace: &str,
    name: &str,
) -> Result<WaitWindow> {
    let now = chrono::Utc::now();
    let created = restore
        .metadata
        .creation_timestamp
        .as_ref()
        .map(|t| t.0.as_second())
        .unwrap_or_else(|| now.timestamp());

    // Already open: honor the stamp verbatim (the window survives restarts).
    if restore
        .status
        .as_ref()
        .is_some_and(|s| s.wait_started_at.is_some())
    {
        return Ok(WaitWindow::Open(effective_wait_anchor(restore, created)));
    }
    // No `waitTimeout` ⇒ nothing measures a window; don't stamp one.
    // `wait_remaining_secs`/`wait_deadline_rfc3339` both return `None` here.
    if restore
        .spec
        .policy
        .as_ref()
        .and_then(|p| p.wait_timeout.as_deref())
        .is_none()
    {
        return Ok(WaitWindow::Open(created));
    }
    let at = now.to_rfc3339();
    tracing::debug!(%namespace, restore = %name, wait_started_at = %at, "waitTimeout window opened");
    io::patch_status(api, name, serde_json::json!({ "waitStartedAt": at })).await?;
    Ok(WaitWindow::Open(now.timestamp()))
}
