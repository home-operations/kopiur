//! Best-effort securityContext-compatibility **admission warnings** — the earliest possible
//! surface (at `kubectl apply`). Non-blocking and fail-open: the authoritative checks are the
//! reconcile-time condition and the mover's runtime readability preflight.
//!
//! The webhook sees only the *recipe* securityContext (resolved over the hardened base, so
//! the mover's default `fsGroup` is accounted for — it always has one), and warns only when
//! the recipe **explicitly pins** a `runAsUser` — otherwise the mover UID is undetermined
//! and we stay silent. We warn only on a near-certain `LikelyIncompatible` verdict.
//!
//! Two things it is blind to, both of which can only make a warning WRONG, never missing:
//!
//! - **`moverDefaults`** — a repository-level `runAsUser`/`fsGroup` it cannot see.
//! - **`inheritSecurityContextFrom`** — resolved from a live pod at reconcile time, which
//!   admission cannot do. Its inherited `fsGroup`/`supplementalGroups` land in the mover's
//!   group set and can soften a UID mismatch to `Unknown`, so judging an inherit recipe from
//!   its explicit context alone would warn about a mismatch that does not exist.

use api::common::MoverSpec;
use api::secctx_compat::{self, MoverReadCompat, MoverWriteIdentity, RestoreWriteCompat};
use api::snapshot_policy::Source;
use k8s_openapi::api::core::v1::Pod;
use kopiur_api as api;
use kube::api::ListParams;
use kube::{Api, Client};

/// The mover's recipe-level read identity, but ONLY when `runAsUser` is explicitly pinned in
/// the recipe (so the webhook can actually decide). `None` ⇒ stay silent.
fn pinned_mover_identity(mover: Option<&MoverSpec>) -> Option<secctx_compat::MoverIdentity> {
    let m = mover?;
    // An inherit recipe's real identity is only known at reconcile time — a live workload
    // pod for `workloadSelector`/`pvcConsumer`, the backup's recorded metadata
    // (`Snapshot.status.recorded`) for the restore-only `snapshot` variant. Judging it from
    // the explicit context alone would miss the inherited values that soften a mismatch,
    // producing a warning that contradicts what the operator actually does. (The two were
    // mutually exclusive before, so this path never spoke; the guard keeps that silence now
    // that they combine.) Deliberately `is_some()`, not a per-variant match: EVERY inherit
    // mode resolves at reconcile, so a new variant is silent here by default.
    if m.inherit_security_context_from.is_some() {
        return None;
    }
    // Resolve the hardened base into the recipe rather than reading the raw spec: the
    // mover ALWAYS runs with `fsGroup: 65532` (hardened_pod_security_context) even when a
    // recipe pins nothing but `runAsUser`, so the raw spec reports no fsGroup for a mover
    // that certainly has one. That mattered little while fsGroup only softened a group
    // comparison; with a writable source (#254) it decides the verdict outright, and the
    // raw view would warn `LikelyIncompatible` for exactly the configuration the flag
    // exists to enable — while the controller, which resolves properly, says
    // `FsGroupMayApply`. Two layers contradicting each other is worse than either.
    //
    // `defaults: None` keeps this hardened ⊂ recipe: the repository's `moverDefaults` is
    // still invisible here (see the module docs), so this is strictly closer to runtime,
    // not equal to it. Fail-open still applies.
    let resolved = kopiur_api::common::resolve_mover(
        None,
        m.security_context.as_ref(),
        m.pod_security_context.as_ref(),
        None,
        None,
        None,
    )
    // Same `privilegedMode` grant the controller applies (#552): a privileged backup is
    // root with DAC_OVERRIDE (reads everything); plain root is judged like any other UID.
    .with_privileged_mode(m.privileged_mode, api::common::MoverOperation::Backup);
    let id = secctx_compat::mover_identity(
        &resolved.security_context,
        resolved.pod_security_context.as_ref(),
    );
    // Only when the recipe pins a UID (container or pod) — else the resolved UID is
    // unknown. The hardened base sets `runAsNonRoot` but NOT `runAsUser`, so a recipe that
    // pins no UID still resolves to `None` here and stays silent, as before.
    id.uid.map(|_| id)
}

/// One checkable backup source: the PVC to assess, and how the mover will mount it.
struct ClaimMount<'a> {
    /// The `source.pvc` name to look for consuming pods of.
    claim: &'a str,
    /// The source's effective `readOnly`. A read-write mount lets the kubelet apply the
    /// mover's `fsGroup` to the tree, which changes the verdict (see `assess_read_compat`).
    read_only: bool,
}

/// Best-effort admission warnings for a backup config's `source.pvc` entries. Fails open:
/// no client, no pods, or any error → no warning.
pub async fn backup_warnings(
    client: Option<&Client>,
    namespace: Option<&str>,
    mover: Option<&MoverSpec>,
    sources: &[Source],
) -> Vec<String> {
    let (Some(client), Some(ns)) = (client, namespace) else {
        return Vec::new();
    };
    let Some(mover_id) = pinned_mover_identity(mover) else {
        return Vec::new();
    };
    // Only PVC sources can be checked at admission (pvcSelector is dynamic; NFS has no pod).
    // Each carries its own mount mode: `readOnly` is per-source, and it decides whether
    // the mover's fsGroup can reach the tree at all — a bare bool in a tuple here would
    // be unreadable at the use site 20 lines down.
    let claims: Vec<ClaimMount<'_>> = sources
        .iter()
        .filter_map(|s| {
            s.pvc.as_ref().map(|p| ClaimMount {
                claim: p.name.as_str(),
                read_only: kopiur_api::snapshot_policy::source_read_only(s),
            })
        })
        .collect();
    if claims.is_empty() {
        return Vec::new();
    }
    let pods = match Api::<Pod>::namespaced(client.clone(), ns)
        .list(&ListParams::default())
        .await
    {
        Ok(list) => list.items,
        Err(_) => return Vec::new(),
    };

    let mut warnings = Vec::new();
    for ClaimMount { claim, read_only } in claims {
        // `workload_identities` mounts-the-claim + excludes kopiur mover pods (shared core).
        let identities = secctx_compat::workload_identities(&pods, claim);
        if let MoverReadCompat::LikelyIncompatible { .. } =
            secctx_compat::assess_read_compat(&mover_id, &identities, read_only)
        {
            warnings.push(format!(
                "securityContext: the mover's UID likely cannot read the source PVC `{claim}` \
                 (no shared UID or group with its workload), so the backup may fail or skip \
                 files. Fix: set mover.inheritSecurityContextFrom.pvcConsumer, or a matching \
                 runAsUser/fsGroup"
            ));
        }
    }
    warnings
}

/// Best-effort restore-direction admission warning. Fails open.
pub async fn restore_warnings(
    client: Option<&Client>,
    namespace: Option<&str>,
    mover: Option<&MoverSpec>,
    target_pvc: Option<&str>,
) -> Vec<String> {
    let (Some(client), Some(ns), Some(claim)) = (client, namespace, target_pvc) else {
        return Vec::new();
    };
    let Some(m) = mover else {
        return Vec::new();
    };
    let Some(sc) = m.security_context.as_ref() else {
        return Vec::new();
    };
    let write_id: MoverWriteIdentity =
        secctx_compat::mover_write_identity(sc, m.pod_security_context.as_ref());
    // Need a pinned write UID to say anything confident.
    if write_id.uid.is_none() {
        return Vec::new();
    }
    let pods = match Api::<Pod>::namespaced(client.clone(), ns)
        .list(&ListParams::default())
        .await
    {
        Ok(list) => list.items,
        Err(_) => return Vec::new(),
    };
    let consumer = secctx_compat::workload_identities(&pods, claim)
        .into_iter()
        .next();
    if let RestoreWriteCompat::LikelyIncompatible { .. } =
        secctx_compat::assess_restore_compat(&write_id, consumer.as_ref())
    {
        vec![format!(
            "securityContext: the workload that will use the restore target `{claim}` likely \
             cannot read what the mover writes (no shared UID or fsGroup). Fix: set \
             mover.inheritSecurityContextFrom.workloadSelector, or a matching runAsUser/fsGroup"
        )]
    } else {
        Vec::new()
    }
}

#[cfg(test)]
mod tests;
