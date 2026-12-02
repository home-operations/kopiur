//! Resolving a mover's effective security contexts: the recipe layer plus any
//! inherited/recorded contexts.

use k8s_openapi::api::core::v1::{PodSecurityContext, SecurityContext};

use kopiur_api::common::{InheritSecurityContextFrom, MoverSpec};

use super::{
    InheritOutcome, ResolvedMoverSecurity, SnapshotRecordedSource, inherit_source_missing_message,
    live_inherit_source_label, resolve_inherited_security_context,
    resolve_pvc_consumer_security_context,
};
use crate::error::{Error, Result};

/// The mover's **recipe-layer** container AND pod security contexts, plus how they were
/// arrived at. Each context is `None` when unset (the Job builder then applies the hardened
/// container default and no pod context). The result feeds BOTH the privileged-mover gate and
/// the mover `Job`, so an inherited root context — container or pod — is gated exactly like an
/// explicit one.
///
/// When `inheritSecurityContextFrom` is set, the workload's contexts are copied and the
/// recipe's **explicit** `securityContext`/`podSecurityContext` are then overlaid on top via
/// [`kopiur_api::common::merge_context_pair`] (explicit wins; the winning layer's effective
/// UID/GID is promoted so a lower layer's container-level value can never shadow it across
/// dimensions). The two are layers, not alternatives: what you wrote always wins, and
/// inheritance fills in whatever the workload pins that you left blank. Doing the overlay
/// here — rather than threading a fourth layer through
/// [`kopiur_api::common::resolve_mover`] — keeps that function and all seven of its call sites
/// untouched, and is identical to a flat four-layer merge because the pair merge is
/// associative: the effective identity resolves to
/// `explicit.or(inherited).or(moverDefaults).or(hardened)` — the highest layer that pins one.
///
/// One exception to "explicit wins": an inherited `runAsUser: 0` under an explicit
/// `runAsNonRoot: true` is normalized by INV-1 ([`kopiur_api::invariants`]) into a *root*
/// mover, because the kubelet rejects that pair outright. Only `runAsUser` can de-escalate an
/// inherited root UID; the result stays privileged-gated either way.
///
/// The returned [`ResolvedMoverSecurity::outcome`] carries the *provenance* so callers can
/// report the mover's identity from what actually happened. Asserting compatibility from the
/// fact that a given branch ran is exactly the defect this signature exists to prevent.
///
/// `source_pvc` is the backup source claim name, used only by the
/// `inheritSecurityContextFrom.pvcConsumer` mode to discover the workload that mounts it;
/// pass `None` for restore/maintenance movers (which have no backup source — `pvcConsumer`
/// then fails with an actionable error, as it is backup-source-only).
///
/// `recorded` is the resolved recorded-identity source for the restore-only
/// `inheritSecurityContextFrom.snapshot` mode: the RESTORE reconciler resolves the
/// `Snapshot` CR (and its `status.recorded`) BEFORE this call and passes it here; every
/// other caller passes `None` (the variant is admission-rejected on their kinds, so a
/// `snapshot` inherit without a source is a defensive `Invariant` error, never a panic).
pub async fn resolve_mover_security_contexts(
    client: &kube::Client,
    ns: &str,
    mover: Option<&MoverSpec>,
    source_pvc: Option<&str>,
    recorded: Option<&SnapshotRecordedSource>,
) -> Result<ResolvedMoverSecurity> {
    let Some(m) = mover else {
        return Ok(ResolvedMoverSecurity {
            contexts: (None, None),
            outcome: InheritOutcome::NotRequested,
            unfiltered_pods: None,
        });
    };
    // `unfiltered_pods` is `Some` ONLY for `pvcConsumer` — see `ResolvedMoverSecurity`.
    let resolved = match &m.inherit_security_context_from {
        Some(InheritSecurityContextFrom::WorkloadSelector(sel)) => {
            resolve_inherited_security_context(client, ns, sel)
                .await
                .map(|source| (source, None))
        }
        Some(InheritSecurityContextFrom::PvcConsumer(pc)) => {
            resolve_pvc_consumer_security_context(client, ns, source_pvc, pc.container.as_deref())
                .await
                .map(|(source, pods)| (source, Some(pods)))
        }
        Some(InheritSecurityContextFrom::Snapshot(_)) => {
            let Some(source) = recorded else {
                // Backup/maintenance callers pass `None`, and the validators make the
                // variant unreachable on their kinds — so reaching this arm without a
                // source is an operator bug, reported actionably instead of panicking.
                return Err(Error::Invariant(format!(
                    "mover.inheritSecurityContextFrom.snapshot is restore-only but reached a \
                     non-restore reconciler in namespace `{ns}`. This is a kopiur bug; please \
                     report it. Workaround: set mover.securityContext."
                )));
            };
            match &source.meta {
                // The recorded identity IS the inherited layer; no pod IO at all.
                Some(meta) => return Ok(resolved_from_recorded(m, &source.snapshot, meta)),
                // A permanent-shaped hold, phrased as MissingDependency so the
                // fallback machinery below can proceed on an explicit pinned
                // identity exactly like the live-pod modes; the restore
                // reconciler turns the propagated error into the
                // `MissingRecordedIdentity` condition + slow requeue.
                None => Err(Error::MissingDependency(format!(
                    "Snapshot `{}` carries no recorded identity (`status.recorded`); it is older \
                     than this feature or was not made by kopiur. Fix: set \
                     mover.securityContext, or use inheritSecurityContextFrom.workloadSelector.",
                    source.snapshot
                ))),
            }
        }
        None => {
            return Ok(ResolvedMoverSecurity {
                contexts: (m.security_context.clone(), m.pod_security_context.clone()),
                outcome: InheritOutcome::NotRequested,
                unfiltered_pods: None,
            });
        }
    };
    let (source, unfiltered_pods) = match resolved {
        Ok(ok) => ok,
        // The workload isn't there to read (scaled to zero, mid-rollout, bad selector). If the
        // recipe wrote a context that pins a real identity, that context IS the deliberate
        // fallback — proceed on it rather than holding the run. The reconciler reports this.
        //
        // The predicate is `effective_run_as_user(..).is_some()`, NOT "a context field exists":
        // a context that pins no identity (say, seccomp only) cannot stand in for a workload's,
        // so falling back on it would just produce a wrong-UID run while claiming to have a
        // plan. Keying on a pinned identity also makes this mutually exclusive with the
        // pins-nothing warning by construction — the two can never fire for the same run.
        Err(Error::MissingDependency(reason))
            if kopiur_api::common::effective_run_as_user(
                m.security_context.as_ref(),
                m.pod_security_context.as_ref(),
            )
            .is_some() =>
        {
            return Ok(ResolvedMoverSecurity {
                contexts: (m.security_context.clone(), m.pod_security_context.clone()),
                outcome: InheritOutcome::Fallback { reason },
                unfiltered_pods: None,
            });
        }
        // A LIVE-pod inherit that resolved nothing, with NO pinned fallback (#464): the
        // workload is scaled to zero, the selector matches nothing, the named container is
        // absent, or the matched pod sets no context at all. This is a hold a human must
        // clear, not a transient blip, so it gets its own typed error — the reconcilers park
        // it behind the registered `SecurityContextResolved=False` gate on the slow structural
        // cadence, with a message that NAMES the selector. Before #464 it propagated as a bare
        // `MissingDependency`: a fast, condition-less retry loop with a generic message.
        //
        // `live_inherit_source_label` returning `None` is what keeps the OTHER unresolvable
        // modes exactly as they are: the restore-only `snapshot` variant stays a
        // `MissingDependency` so the restore reconciler's `MissingRecordedIdentity` arm still
        // catches it, and a `pvcConsumer` with no source PVC at all stays one too (a spec
        // error, where "scale the workload up" would be the wrong advice).
        Err(Error::MissingDependency(reason)) => {
            return match live_inherit_source_label(
                m.inherit_security_context_from.as_ref(),
                source_pvc,
            ) {
                Some(source) => Err(Error::InheritSourceMissing(inherit_source_missing_message(
                    &source, &reason,
                ))),
                None => Err(Error::MissingDependency(reason)),
            };
        }
        // Everything else propagates, including `Error::Kube` (e.g. a 403 listing pods).
        // A workload that isn't running is workload state; a broken API call is an operator
        // misconfiguration, and silently degrading it to a fallback would mint wrong-UID
        // backups namespace-wide until somebody noticed. Requeue instead.
        Err(e) => return Err(e),
    };
    let outcome = InheritOutcome::Inherited {
        pod: source.pod.clone(),
        container: source.container.clone(),
        uid: source.uid(),
        pins_identity: source.pins_identity(),
    };
    // `inherited ⊂ explicit`: the recipe's explicit context is the higher layer, so each field
    // it sets wins and the inherited value fills the rest. The pair merge (NOT the lone
    // per-dimension helpers) so a workload that pins its uid at the pod level cannot later be
    // shadowed by a lower layer's container-level value in `resolve_mover`.
    let (inherited_sc, inherited_psc) = source.contexts;
    Ok(ResolvedMoverSecurity {
        contexts: kopiur_api::common::merge_context_pair(
            inherited_sc.as_ref(),
            inherited_psc.as_ref(),
            m.security_context.as_ref(),
            m.pod_security_context.as_ref(),
        ),
        outcome,
        unfiltered_pods,
    })
}

/// Pure core of the `inheritSecurityContextFrom.snapshot` arm: synthesize the
/// inherited layer from the backup's recorded identity and fold the recipe's
/// explicit context over it — the exact shape live-pod inherit produces, so the
/// Phase-1 identity-aware ladder, INV-1 normalization, and the privileged-mover
/// gate all apply downstream with zero new code. A recorded root UID (uid 0) is
/// therefore gated exactly like an inherited-from-a-live-root-pod one.
///
/// Layer placement is a stated semantic: the synthesized layer enters
/// `resolve_mover` as the recipe layer, so backup-time recorded values (including
/// the near-always-present fsGroup) sit ABOVE the restore cluster's
/// `moverDefaults` — faithful reproduction of the identity the data expects wins
/// over restore-side operational defaults. The recorded `src` provenance rides the
/// outcome so condition text can be honest about whether that identity ever
/// tracked a workload.
pub(crate) fn resolved_from_recorded(
    m: &MoverSpec,
    snapshot: &str,
    meta: &kopiur_api::recorded::RecordedSnapshotMeta,
) -> ResolvedMoverSecurity {
    // uid/gid go on the container dimension, fsGroup on the pod dimension —
    // `merge_context_pair`'s identity promotion makes the placement immaterial
    // for precedence, and fsGroup is pod-only in Kubernetes.
    let inherited_sc = SecurityContext {
        run_as_user: meta.uid,
        run_as_group: meta.gid,
        ..Default::default()
    };
    let inherited_psc = PodSecurityContext {
        fs_group: meta.fs_group,
        ..Default::default()
    };
    ResolvedMoverSecurity {
        contexts: kopiur_api::common::merge_context_pair(
            Some(&inherited_sc),
            Some(&inherited_psc),
            m.security_context.as_ref(),
            m.pod_security_context.as_ref(),
        ),
        outcome: InheritOutcome::InheritedFromSnapshot {
            snapshot: snapshot.to_string(),
            uid: meta.uid,
            src: meta.src,
        },
        unfiltered_pods: None,
    }
}
