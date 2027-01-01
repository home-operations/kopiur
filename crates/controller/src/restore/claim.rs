//! Driving ONE populator claim through its handshake: dispatch over its phase,
//! the rebind finalize, an already-bound claim, and a hijacked populate.

use super::*;

/// Dispatch ONE claim on this pass: settle it, re-arm it, or drive its
/// handshake. Exhaustive over [`ClaimDrive`].
#[allow(clippy::too_many_arguments)]
pub(super) async fn drive_one_claim(
    ctx: &Context,
    restore: &Restore,
    api: &Api<Restore>,
    namespace: &str,
    name: &str,
    claimants: &Claimants,
    prev: &std::collections::BTreeMap<String, kopiur_api::RestoreClaimStatus>,
    rebound: &std::collections::BTreeMap<String, String>,
    cache: &mut PassCache,
    (claim, uid): (&str, &str),
    drive: ClaimDrive,
) -> Result<ClaimOutcome> {
    let record = prev.get(claim);
    match drive {
        // Terminal under the LIVE claimant's uid. Nothing to do — except finish
        // a reap whose best-effort delete did not land: a `Populated`/
        // `AlreadyBound` claim whose finalize stripped the PV annotation and
        // then died before deleting the prime, leaving an orphan nothing else
        // collects.
        //
        // Gated by [`settled_artifacts_reapable`], which is NARROWER than the
        // reaper's own reason gate: a `Failed` claim's mover Job and prime are
        // the evidence its own message points the user at ("see the Job/pod
        // logs"), restore movers carry no TTL, and pre-#443 both survived until
        // the user acted. They are reclaimed on re-arm or when the record is
        // dropped — i.e. when the user follows the documented remedy and
        // re-creates the claiming PVC.
        ClaimDrive::Settled => {
            let carried = record.cloned().unwrap_or_default();
            if claimants.prime_live(uid) && settled_artifacts_reapable(&carried) {
                reap_claim_artifacts(
                    ctx,
                    restore,
                    namespace,
                    claim,
                    uid,
                    carried.reason.as_deref(),
                    None,
                )
                .await?;
            }
            Ok(ClaimOutcome {
                record: carried,
                requeue: 600,
                event: None,
                after_patch: None,
            })
        }
        // The claimant was deleted and re-created: reap the dead claim's
        // artifacts under the RECORDED uid, then record the re-arm and come back
        // promptly to drive the fresh claim from a clean slate. This is how a
        // failed claim is retried.
        ClaimDrive::ReArm { stale_uid } => {
            reap_claim_artifacts(
                ctx,
                restore,
                namespace,
                claim,
                &stale_uid,
                record.and_then(|r| r.reason.as_deref()),
                rebound.get(&stale_uid).map(String::as_str),
            )
            .await?;
            Ok(ClaimOutcome {
                record: kopiur_api::RestoreClaimStatus {
                    uid: Some(uid.to_string()),
                    phase: Some(RestoreClaimPhase::Pending),
                    reason: Some(ClaimReason::ClaimRecreated.as_str().to_string()),
                    message: Some(format!(
                        "populator: claiming PVC `{claim}` was re-created; deleted the old prime \
                         PVC, Job and volume and restarting this claim."
                    )),
                    ..Default::default()
                },
                requeue: 5,
                event: None,
                after_patch: None,
            })
        }
        ClaimDrive::Drive => {
            let consumer = claimants
                .consumers
                .iter()
                .find(|c| c.name_any() == claim)
                .ok_or_else(|| Error::Invariant(format!("claimant `{claim}` vanished mid-pass")))?;
            let job = record
                .and_then(|r| r.job.clone())
                .unwrap_or_else(|| populate_job_name(name, uid));
            let job_reuse = if job == legacy_populate_job_name(name) {
                JobNameReuse::LegacyShared
            } else {
                JobNameReuse::Fresh
            };
            let cc = ClaimContext {
                consumer,
                consumer_name: claim.to_string(),
                uid: uid.to_string(),
                prime_name: prime_pvc_name(uid),
                job_name: job,
                job_reuse,
                prev: record,
            };
            let mut outcome =
                drive_claim(ctx, restore, api, namespace, &cc, rebound, cache).await?;
            // A claim that made it has no retry left to track. Exhaustive, so a
            // new claim phase must decide whether it keeps the record.
            match outcome.record.phase.as_ref() {
                Some(RestoreClaimPhase::Populated | RestoreClaimPhase::AlreadyBound) => {
                    outcome.record.retry = None;
                }
                Some(
                    RestoreClaimPhase::Pending
                    | RestoreClaimPhase::Populating
                    | RestoreClaimPhase::Rebinding
                    | RestoreClaimPhase::Failed
                    | RestoreClaimPhase::Unknown(_),
                )
                | None => {}
            }
            Ok(outcome)
        }
    }
}

/// Run ONE claim's populator handshake. Exhaustive over
/// [`PopulatorHandshake`], so a new binding state cannot compile until it is
/// handled per claim.
async fn drive_claim(
    ctx: &Context,
    restore: &Restore,
    api: &Api<Restore>,
    namespace: &str,
    cc: &ClaimContext<'_>,
    rebound: &std::collections::BTreeMap<String, String>,
    cache: &mut PassCache,
) -> Result<ClaimOutcome> {
    match populator_handshake(cc.consumer, rebound.get(&cc.uid).map(String::as_str)) {
        // The handover landed: restore the PV's reclaim policy, GC the
        // artifacts, record the claim as populated.
        PopulatorHandshake::FinalizeRebound { pv } => {
            claim_finalize_rebound(ctx, restore, api, cc, &pv).await
        }
        // Rebind issued; wait for the PV controller to bind our PV to the claim.
        PopulatorHandshake::AwaitingBind => Ok(ClaimOutcome {
            record: cc.record(
                RestoreClaimPhase::Rebinding,
                ClaimReason::PopulatingPrimePvc,
                format!(
                    "populator: the restored volume is rebound to claiming PVC \
                     `{}`; waiting for the PersistentVolume controller to bind it",
                    cc.consumer_name
                ),
            ),
            requeue: 5,
            event: None,
            after_patch: None,
        }),
        // #233 per claim: the claim is already bound, so there is nothing to
        // populate. Complete as a truthful no-op and reap anything that can
        // never be handed over.
        PopulatorHandshake::NothingToPopulate => {
            claim_already_bound(ctx, &ArtifactScope::of(restore, namespace), cc, None).await
        }
        // Our rebind was issued but a different PV won the claim: the handover
        // is lost. Same no-op ending, but our PV holds the restored data — keep
        // it (forced `Retain`).
        PopulatorHandshake::LostRebind { pv } => {
            claim_already_bound(ctx, &ArtifactScope::of(restore, namespace), cc, Some(&pv)).await
        }
        // Unbound claim, no rebind outstanding: populate it.
        PopulatorHandshake::Populate => {
            claim_populate(ctx, restore, api, namespace, cc, cache).await
        }
    }
}

/// The claim's prime PV is bound to it: settle the PV's reclaim policy, GC the
/// populate artifacts, and record the outcome.
///
/// The message branches on the claim's PINNED resolution, not on whether a
/// selection was dispatched: a deferred selector may itself have found nothing
/// under `Continue`. A real restore records `RestoreSucceeded`; deploy-or-restore
/// records `NoSnapshotContinue`, so an empty outcome is self-describing rather
/// than claiming data was written.
async fn claim_finalize_rebound(
    ctx: &Context,
    restore: &Restore,
    api: &Api<Restore>,
    cc: &ClaimContext<'_>,
    pv_name: &str,
) -> Result<ClaimOutcome> {
    // Re-read the pin FRESH: for a deferred restore the MOVER pins it in its own
    // terminal PATCH, which the cached `restore` may not yet reflect when a
    // PVC/PV bind event triggers this finalize.
    //
    // WHERE it pins depends on the Job, which is why `claim_finalize_pin` is an
    // exhaustive match on [`JobNameReuse`] rather than an `or_else` chain: a
    // `Fresh` claim's mover writes `status.claims.<pvc>.resolved` and must never
    // read the top level (that would let it inherit a sibling's pin), while an
    // adopted `LegacyShared` Job carries no `claimKey` and therefore pins the
    // TOP-LEVEL `status.resolved` — without that fallback an in-flight legacy
    // restore finalizes as "provisioned an empty volume" over a real one.
    let live_status = api
        .get_opt(&restore.name_any())
        .await?
        .and_then(|r| r.status);
    let live = claim_finalize_pin(
        cc.job_reuse,
        live_status
            .as_ref()
            .and_then(|s| s.claims.get(&cc.consumer_name).cloned())
            .and_then(|c| c.resolved),
        cc.prev.and_then(|p| p.resolved.clone()),
        live_status.and_then(|s| s.resolved),
    );
    let restored =
        live.as_ref().and_then(|r| r.resolution) == Some(kopiur_api::ResolutionOutcome::Snapshot);
    let (reason, message) = if restored {
        (
            ClaimReason::RestoreSucceeded,
            format!(
                "populator: restored the snapshot into claiming PVC `{}` and rebound the volume",
                cc.consumer_name
            ),
        )
    } else {
        (
            ClaimReason::NoSnapshotContinue,
            // Wave 2, finding 3c: a derived path that matched nothing names
            // itself and the `sourcePath` override, or an empty volume from a
            // differently-named target looks like a restore with no data.
            with_derived_source_path_hint(
                format!(
                    "populator: no snapshot found; provisioned an empty volume for claiming PVC \
                     `{}` (deploy-or-restore)",
                    cc.consumer_name
                ),
                &restore.spec.source,
                derived_path_for_hint(ctx, restore, cc.prev.and_then(|p| p.source_path.as_deref()))
                    .await
                    .as_deref(),
            ),
        )
    };
    let mut record = cc.record(RestoreClaimPhase::Populated, reason, message);
    record.resolved = live;
    // The handshake is over: the prime and the Job go with it.
    record.pvc_prime = None;
    record.job = None;
    // The teardown is DEFERRED past the end-of-pass status patch, and the order
    // is a data-safety property, not a tidiness one: `finalize_populator` strips
    // the rebind annotation — the only evidence the bound PV came from US — so
    // running it before the status write would leave a crash in between looking
    // like a claim we never touched, and the next pass would relabel it
    // `TargetAlreadyBound` ("no restore ran; delete the PVC") over the volume
    // holding the freshly restored data. See [`PostPatchFinalize`].
    Ok(ClaimOutcome {
        record,
        requeue: 600,
        event: None,
        after_patch: Some(PostPatchFinalize::HandoverComplete {
            job: cc.job_name.clone(),
            prime: cc.prime_name.clone(),
            pv: pv_name.to_string(),
        }),
    })
}

/// The claim is bound to a volume this restore did not hand it. Two very
/// different endings, told apart by `kept_pv`:
///
/// - `None` — the #233 no-op: the claim was already bound long before, nothing
///   was provisioned, no restore ran, the live volume was untouched.
/// - `Some(pv)` — a LOST rebind: a prime WAS provisioned and a restore DID run,
///   but a different volume won the claim, so the restored data sits on a PV we
///   force to `Retain` and hand to the admin.
///
/// A populate still RUNNING when the claim binds elsewhere is neither: it is a
/// HIJACK, and is failed honestly ([`fail_populate_hijacked`]).
async fn claim_already_bound(
    ctx: &Context,
    scope: &ArtifactScope,
    cc: &ClaimContext<'_>,
    kept_pv: Option<&str>,
) -> Result<ClaimOutcome> {
    use k8s_openapi::api::batch::v1::Job;
    use k8s_openapi::api::core::v1::PersistentVolumeClaim;

    let pvc_api: Api<PersistentVolumeClaim> =
        Api::namespaced(ctx.client.clone(), scope.namespace());
    let job_api: Api<Job> = Api::namespaced(ctx.client.clone(), scope.namespace());
    // An object already being deleted is not an artifact to reap: re-issuing the
    // delete (and re-publishing the Event) every heartbeat while it sits
    // Terminating on a finalizer would be pure churn. Neither is an object of
    // the same name that belongs to another run.
    let live =
        |meta: &kube::core::ObjectMeta| meta.deletion_timestamp.is_none() && scope.owns(meta);
    let prime_live = pvc_api
        .get_opt(&cc.prime_name)
        .await?
        .is_some_and(|p| live(&p.metadata));
    let job = job_api
        .get_opt(&cc.job_name)
        .await?
        .filter(|j| live(&j.metadata));
    let bound_volume = cc
        .consumer
        .spec
        .as_ref()
        .and_then(|s| s.volume_name.as_deref())
        .filter(|v| !v.is_empty());

    if let Some(job) = job.as_ref()
        && crate::snapshot::job_terminal_state(job).is_none()
    {
        return fail_populate_hijacked(ctx, scope, job, cc, bound_volume).await;
    }

    let mut artifacts = Vec::new();
    if prime_live {
        artifacts.push(format!("prime PVC `{}`", cc.prime_name));
    }
    if job.is_some() {
        artifacts.push(format!("populate Job `{}`", cc.job_name));
    }
    let mut event = None;
    if !artifacts.is_empty() || kept_pv.is_some() {
        let action = match kept_pv {
            Some(pv) => PrimePvAction::ForceRetain(pv),
            None => PrimePvAction::Leave,
        };
        finalize_populator(ctx, scope, &cc.job_name, &cc.prime_name, action).await?;
        event = Some(ClaimEvent {
            reason: ORPHANED_PRIME_REAPED_REASON,
            action: RECREATE_CLAIM_TO_RESTORE_ACTION,
            message: reaped_populate_artifacts_note(&artifacts, &cc.consumer_name, kept_pv),
        });
    }
    let (reason, message) = match kept_pv {
        Some(pv) => (
            ClaimReason::LostRebind,
            lost_rebind_message(&cc.consumer_name, pv),
        ),
        None => (
            ClaimReason::TargetAlreadyBound,
            target_already_bound_message(&cc.consumer_name, bound_volume),
        ),
    };
    let mut record = cc.record(RestoreClaimPhase::AlreadyBound, reason, message);
    record.pvc_prime = None;
    record.job = None;
    Ok(ClaimOutcome {
        record,
        requeue: 600,
        event,
        after_patch: None,
    })
}

/// The claiming PVC was bound out from under a populate that was STILL RUNNING:
/// some provisioner handed it a volume without honoring its `dataSourceRef`, so
/// the restore we are writing can never be delivered to it.
///
/// This is NOT the already-bound no-op (#233) even though it looks like one from
/// the API: there the claim was bound long before, by an earlier successful
/// restore, and the app is running on its own data. Here the app is about to come
/// up on somebody else's — probably empty — volume, so recording success would
/// tell `kubectl wait`, Flux and Argo that a restore landed when it did not.
/// Fail honestly, cancel the doomed run, and LEAVE the prime PVC in place: it
/// holds the data we were mid-way through writing.
///
/// What keeps that prime standing is [`ClaimReason::artifacts_reapable`], which
/// [`reap_claim_artifacts`] consults and which refuses exactly this reason. It
/// used to be the whole `Restore` short-circuiting on `Failed` at
/// [`phase_is_terminal_at_guard`]; the fan-out relaxes that guard for populators
/// (one failed claim must not stop its siblings), so the two changed together
/// and must stay together — a `Failed`/`PopulateHijacked` claim is `Settled` at
/// [`claim_drive`] and its artifacts are never reapable.
pub(super) async fn fail_populate_hijacked(
    ctx: &Context,
    scope: &ArtifactScope,
    job: &k8s_openapi::api::batch::v1::Job,
    cc: &ClaimContext<'_>,
    bound_volume: Option<&str>,
) -> Result<ClaimOutcome> {
    let msg = populate_hijacked_message(&cc.consumer_name, bound_volume);
    if scope.is_central() {
        // `job` is this restore's (the caller checked its label). Delete exactly
        // that object, and nothing else by name: the operator namespace holds
        // other tenants' objects, and a central Job has no work-spec ConfigMap.
        io::delete_exact(
            &Api::<k8s_openapi::api::batch::v1::Job>::namespaced(
                ctx.client.clone(),
                scope.namespace(),
            ),
            &job.metadata,
        )
        .await?;
    } else {
        io::delete_mover_run(&ctx.client, scope.namespace(), &cc.job_name).await?;
    }
    let mut record = cc.record(
        RestoreClaimPhase::Failed,
        ClaimReason::PopulateHijacked,
        msg.clone(),
    );
    // The Job is cancelled; the prime deliberately survives, so keep naming it.
    record.job = None;
    record.pvc_prime = Some(cc.prime_name.clone());
    Ok(ClaimOutcome {
        record,
        requeue: 600,
        after_patch: None,
        event: Some(ClaimEvent {
            reason: POPULATE_HIJACKED_REASON,
            action: RECREATE_CLAIM_TO_RESTORE_ACTION,
            message: msg,
        }),
    })
}

/// The source decision for one claim, or the parked record that stands in for
/// one. Closed so "no selection" can never be silently read as
/// deploy-or-restore.
pub(super) enum ClaimResolution {
    /// Restore this selection into the claim's prime PVC.
    Restore(Box<RestoreSelection>),
    /// Deploy-or-restore: no snapshot matched and `Continue` chose an empty
    /// volume, so the freshly provisioned prime IS the result.
    EmptyVolume,
    /// The claim cannot proceed this pass; this record says why.
    Parked(Box<ClaimOutcome>),
}
