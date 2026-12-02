//! Per-pass and per-claim state threaded through the fanned-out populator.

use super::*;

/// The `fromPolicy` referents ONE fan-out pass resolves — the `SnapshotPolicy`
/// and the `identityDefaults` of the repository it belongs to.
///
/// Fetched once and shared by every claim: the per-PVC source path is derived
/// from the SAME policy for all of them, so N claims must not mean N
/// `SnapshotPolicy` GETs plus N repository resolutions on every 15 s requeue.
pub(super) struct FromPolicyReferents {
    pub(super) config: kopiur_api::SnapshotPolicy,
    pub(super) namespace: String,
    pub(super) identity_defaults: Option<kopiur_api::IdentityDefaults>,
}

/// Per-pass caches shared by every claim of one [`drive_populator_fanout`] pass.
#[derive(Default)]
pub(super) struct PassCache {
    /// StorageClass name → whether it binds late (`WaitForFirstConsumer`). One
    /// cluster-scoped GET per distinct class, not per claim.
    pub(super) wffc: std::collections::BTreeMap<String, bool>,
    /// The `fromPolicy` referents, resolved lazily on the first claim that
    /// actually needs to resolve a source.
    pub(super) from_policy: Option<std::sync::Arc<FromPolicyReferents>>,
    /// Set when the repository gate VERIFIED the repository is suspended or not
    /// `Ready`: every claim still awaiting its first launch
    /// ([`claim_awaiting_launch`]) parks instead of launching.
    pub(super) repository_hold: Option<Box<RepositoryHold>>,
}

impl PassCache {
    /// Whether this claim's `StorageClass` binds late, memoized per class.
    pub(super) async fn storage_class_is_wffc(
        &mut self,
        ctx: &Context,
        consumer: &k8s_openapi::api::core::v1::PersistentVolumeClaim,
    ) -> Result<bool> {
        let Some(scn) = consumer
            .spec
            .as_ref()
            .and_then(|s| s.storage_class_name.clone())
        else {
            return Ok(false);
        };
        if let Some(known) = self.wffc.get(&scn) {
            return Ok(*known);
        }
        let late = consumer_storage_class_is_wffc(ctx, consumer).await?;
        self.wffc.insert(scn, late);
        Ok(late)
    }

    /// The `fromPolicy` referents for this pass, fetched at most once.
    pub(super) async fn policy_referents(
        &mut self,
        ctx: &Context,
        restore: &Restore,
        namespace: &str,
        from: &kopiur_api::restore::FromPolicy,
    ) -> Result<std::sync::Arc<FromPolicyReferents>> {
        if let Some(cached) = &self.from_policy {
            return Ok(cached.clone());
        }
        let cfg_ns = from.namespace.as_deref().unwrap_or(namespace).to_string();
        let cfg_api: Api<kopiur_api::SnapshotPolicy> = Api::namespaced(ctx.client.clone(), &cfg_ns);
        let config = cfg_api.get_opt(&from.name).await?.ok_or_else(|| {
            Error::MissingDependency(format!("SnapshotPolicy {cfg_ns}/{}", from.name))
        })?;
        let repo = resolve_restore_repository(ctx, restore, namespace).await?;
        let referents = std::sync::Arc::new(FromPolicyReferents {
            config,
            namespace: cfg_ns,
            identity_defaults: repo.identity_defaults.clone(),
        });
        self.from_policy = Some(referents.clone());
        Ok(referents)
    }
}

/// One claim's identity within a pass: the objects it owns and the record it is
/// building on.
pub(super) struct ClaimContext<'a> {
    pub(super) consumer: &'a k8s_openapi::api::core::v1::PersistentVolumeClaim,
    pub(super) consumer_name: String,
    pub(super) uid: String,
    pub(super) prime_name: String,
    pub(super) job_name: String,
    pub(super) job_reuse: JobNameReuse,
    /// The record this claim carried into the pass (`None` for a fresh claim).
    pub(super) prev: Option<&'a kopiur_api::RestoreClaimStatus>,
}

impl ClaimContext<'_> {
    /// A record for this claim in `phase`/`reason`, carrying forward every
    /// controller-owned field that is still true. Mover-owned fields
    /// (`observedAt`/`logTail`/`failure`) are deliberately left `None` — the
    /// controller never writes them, and [`claim_merge_body`] strips them so a
    /// controller pass can never blank what a claim's own mover wrote.
    pub(super) fn record(
        &self,
        phase: RestoreClaimPhase,
        reason: ClaimReason,
        message: impl Into<String>,
    ) -> kopiur_api::RestoreClaimStatus {
        kopiur_api::RestoreClaimStatus {
            uid: Some(self.uid.clone()),
            phase: Some(phase),
            reason: Some(reason.as_str().to_string()),
            message: Some(message.into()),
            source_path: self.prev.and_then(|p| p.source_path.clone()),
            resolved: self.prev.and_then(|p| p.resolved.clone()),
            pvc_prime: self.prev.and_then(|p| p.pvc_prime.clone()),
            job: self.prev.and_then(|p| p.job.clone()),
            wait_started_at: self.prev.and_then(|p| p.wait_started_at.clone()),
            observed_at: None,
            log_tail: None,
            failure: None,
            retry: self.prev.and_then(|p| p.retry.clone()),
        }
    }
}

/// What one claim's pass produced: the record to merge, how soon to come back,
/// an Event to publish IF the claim actually transitioned, and any teardown that
/// must be SEQUENCED AFTER the status patch.
pub(super) struct ClaimOutcome {
    pub(super) record: kopiur_api::RestoreClaimStatus,
    pub(super) requeue: u64,
    pub(super) event: Option<ClaimEvent>,
    /// Deferred teardown for a completed handshake — see [`PostPatchFinalize`].
    pub(super) after_patch: Option<PostPatchFinalize>,
}

/// A completed handshake's teardown, held back until the end-of-pass status
/// patch has landed.
///
/// It exists because ORDER is a data-safety property here: `finalize_populator`
/// strips the rebind annotation that identifies our PV, so it must never run
/// before the status write that records the restore as having happened. The
/// pre-#443 `finalize_populator_success` patched-then-finalized inline; the
/// fan-out has one status write per pass, so the finalize is carried out of the
/// per-claim driver and replayed after it.
///
/// Exhaustive: match it without a `_` arm.
pub(super) enum PostPatchFinalize {
    /// The handover landed: restore the PV's reclaim policy and GC the Job and
    /// the prime PVC.
    HandoverComplete {
        job: String,
        prime: String,
        /// The PV whose stashed original reclaim policy to restore.
        pv: String,
    },
    /// A mover failed because the repository was unreachable and the claim is
    /// going to run again (#813): remove the failed Job so the next attempt can
    /// create one under the same name. Ordered after the status patch for the
    /// same reason as the handover: the patch is what records that this Job's
    /// failure was counted, so a crash in between replays the delete instead of
    /// counting the failure twice.
    ReapFailedRun {
        job: String,
        /// The prime PVC to delete too, when it may hold partial data that a
        /// re-run would not replace. `None` keeps the prime for the next
        /// attempt, which is the common case: a connect failure wrote nothing.
        prime: Option<String>,
    },
}

/// A Warning Event a claim wants published, gated by [`claim_transition`] so the
/// 120 s heartbeat cannot inflate one Event's `count` forever.
pub(super) struct ClaimEvent {
    pub(super) reason: &'static str,
    pub(super) action: &'static str,
    pub(super) message: String,
}
