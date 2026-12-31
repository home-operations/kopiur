//! The effective source for one run: which `Source` governs a `Snapshot`, and the
//! kopia source path / identity path it resolves to.

use crate::error::ValidationError;
use crate::snapshot::{PvcTargetRef, SnapshotSourceRef, SnapshotSourceTarget};
use crate::snapshot_policy::SnapshotPolicy;
use crate::snapshot_policy::{self, Source, SourcePathStrategy};
use kube::ResourceExt;

/// The single source one `Snapshot` actually backs up, after resolving
/// `spec.source` (a fanned-out child) against the policy's `sources[]`.
// `PartialEq` only, never `Eq`: `stream` carries a `StreamExec`, which embeds
// k8s-openapi's `LabelSelector` — a `PartialEq`-only type (api-conventions §3).
#[derive(Debug, Clone, PartialEq)]
pub struct EffectiveSource {
    /// Index into `policy.spec.sources` these knobs came from.
    pub index: usize,
    /// The concrete PVC, when this is a PVC-shaped source.
    pub pvc: Option<PvcTargetRef>,
    /// The NFS export path, when this is an NFS source.
    pub nfs_path: Option<String>,
    /// The stream producer, when this is a `stream` source. Mounts nothing: the mover
    /// execs a command and pipes its stdout into kopia, so no `pvc`/`nfs_path` is set
    /// and `read_only` is meaningless (see [`EffectiveSource::read_only`]).
    pub stream: Option<crate::snapshot_policy::StreamSource>,
    /// `sourcePathOverride` from the governing source.
    pub source_path_override: Option<String>,
    /// Whether the mount is read-only.
    pub read_only: bool,
}

impl EffectiveSource {
    /// The kopia source path (and mount path) for this run.
    ///
    /// `sourcePathOverride` wins. Otherwise a PVC yields `/pvc/<name>` or
    /// `/pvc/<namespace>/<name>` depending on the governing source's
    /// [`SourcePathStrategy`], and an NFS source yields its export path.
    ///
    /// The `pvc`-before-`stream` order is safe because the combination is
    /// UNREPRESENTABLE, not because PVC is the better guess: a `Source` is
    /// exactly-one-of, and [`effective_source_in`] refuses a PVC pin against a
    /// source that is not PVC-shaped (see the comment there for what the divergence
    /// used to cost). Every other constructor sets `stream: None` wherever it sets
    /// `pvc`. Anything that starts building an `EffectiveSource` with both must
    /// decide which path is authoritative FIRST — the two consumers
    /// ([`identity_source_path`], which records the manifest, and
    /// `snapshot::build`, which fills the work spec) do not read this function the
    /// same way.
    pub fn kopia_source_path(&self, strategy: SourcePathStrategy) -> Option<String> {
        if let Some(o) = &self.source_path_override {
            return Some(o.clone());
        }
        if let Some(p) = &self.pvc {
            return Some(match strategy {
                SourcePathStrategy::PvcName => format!("/pvc/{}", p.name),
                SourcePathStrategy::PvcNamespacedName => {
                    format!("/pvc/{}/{}", p.namespace, p.name)
                }
            });
        }
        // A stream source records `/stream/<fileName>` — deliberately a different
        // root from `/pvc/...` so a streamed artifact can never share a kopia
        // identity with a volume backup.
        if let Some(stream) = &self.stream {
            return Some(crate::snapshot_policy::stream_source_path(stream));
        }
        self.nfs_path.clone()
    }
}

/// Resolve which source this `Snapshot` covers.
///
/// * `pin: None` — the ordinary single-source case: `sources[0]` governs, and
///   its own `pvc`/`nfs` is the target. Byte-for-byte the old behavior.
/// * `pin: Some(_)` — a fanned-out child: `sourceIndex` selects the governing
///   source's knobs, and the pinned `target` is the concrete PVC.
///
/// An out-of-range `sourceIndex` (the policy shrank mid-run) is a named,
/// terminal error. It is emphatically NOT a fallback to `sources[0]`: silently
/// backing up a different volume than the one the CR names is the worst
/// possible failure mode for a backup operator.
pub fn effective_source(
    policy: &SnapshotPolicy,
    pin: Option<&SnapshotSourceRef>,
) -> Result<EffectiveSource, ValidationError> {
    effective_source_in(
        &policy.spec.sources,
        &policy.namespace().unwrap_or_default(),
        &policy.name_any(),
        pin,
    )
}

/// [`effective_source`] over a bare `sources[]` + namespace + name.
///
/// The webhook validates a `SnapshotPolicySpec` it has no full object for, so the
/// derivation has to be reachable without one. `effective_source` is a thin
/// wrapper over this, which keeps the two on ONE code path — a spec-level
/// derivation that drifted from the object-level one is exactly the class of bug
/// [`identity_source_path_in`] exists to make impossible.
pub fn effective_source_in(
    sources: &[Source],
    policy_namespace: &str,
    policy_name: &str,
    pin: Option<&SnapshotSourceRef>,
) -> Result<EffectiveSource, ValidationError> {
    let index = pin.map(|p| p.source_index as usize).unwrap_or(0);
    let Some(source) = sources.get(index) else {
        return Err(ValidationError::InvalidFieldValue {
            field: "spec.source.sourceIndex".to_string(),
            reason: format!(
                "is {index} but SnapshotPolicy `{policy_name}` now has {} source(s) (it was \
                 edited). Fix: delete this Snapshot and let the schedule re-fire",
                sources.len()
            ),
        });
    };
    let read_only = snapshot_policy::source_read_only(source);
    let common = |pvc: Option<PvcTargetRef>| EffectiveSource {
        index,
        pvc,
        nfs_path: source.nfs.as_ref().map(|n| n.path.clone()),
        stream: source.stream.clone(),
        source_path_override: source.source_path_override.clone(),
        read_only,
    };
    match pin.map(|p| &p.target) {
        // A fanned-out child names its own PVC; the policy source it came from
        // is a selector and has no `pvc` of its own.
        //
        // The governing source must be PVC-SHAPED for that to mean anything, and the
        // check is here rather than downstream so the bad state is unrepresentable:
        // an `EffectiveSource` carrying BOTH a `pvc` target and a `stream` producer
        // has two different kopia paths, and the two consumers pick different ones.
        // `kopia_source_path` checks `pvc` first, so `identity_source_path` (hence the
        // mover's `--override-source`, hence the RECORDED manifest) said `/pvc/data`,
        // while `snapshot::build`'s stream arm derives `/stream/<fileName>` for the
        // work spec — and verification and every `fromPolicy` restore look at the
        // stream path, which no snapshot was ever written under. The quick verify then
        // fails TERMINALLY on a policy whose snapshots are perfectly real.
        //
        // Nothing upstream rejects the input: `validate::snapshot` does not validate
        // `Snapshot.spec.source` at all, and the webhook's pin refusals only fire for a
        // selector policy MISSING a pin and for multi-repo membership. So a
        // hand-written `spec.source: {sourceIndex: 0, target: {pvc: …}}` against a
        // `stream` (or `nfs`) policy is admitted, and this is where it stops.
        //
        // Exhaustive over the wire form rather than an `is_some()` test, so a fifth
        // source form must decide whether a PVC pin means anything for it before it
        // compiles. A malformed source propagates its own error instead of silently
        // accepting the pin.
        Some(SnapshotSourceTarget::Pvc(t)) => match snapshot_policy::source_shape(source)? {
            // Both PVC-shaped: a selector's fanned-out member (the ordinary case), and
            // a plain `pvc:` source addressed by an explicit pin (the pre-existing
            // one-shot shape, unchanged).
            snapshot_policy::SourceShape::PvcSelector(_) | snapshot_policy::SourceShape::Pvc(_) => {
                Ok(common(Some(t.clone())))
            }
            // A stream source's bytes come from a command's stdout and an NFS source's
            // from an export; neither has a PVC to pin, and neither can be MOUNTED as
            // the pinned claim either.
            shape @ (snapshot_policy::SourceShape::Stream(_)
            | snapshot_policy::SourceShape::Nfs(_)) => Err(ValidationError::InvalidFieldValue {
                field: "spec.source.target.pvc".to_string(),
                reason: format!(
                    "pins PVC `{}/{}`, but SnapshotPolicy `{policy_name}` sources[{index}] is a \
                     `{}` source with no PVC. Fix: drop `spec.source`, or point this Snapshot at \
                     a policy whose sources[{index}] is a PVC source",
                    t.namespace,
                    t.name,
                    shape.kind_str(),
                ),
            }),
        },
        None => Ok(common(source.pvc.as_ref().map(|p| PvcTargetRef {
            // A non-selector `pvc:` source is always same-namespace.
            namespace: policy_namespace.to_string(),
            name: p.name.clone(),
        }))),
    }
}

/// **THE** kopia source path a `SnapshotPolicy`'s governing source records —
/// the single derivation every identity site must use (#451).
///
/// # Why this function exists
///
/// Six places resolve a policy's kopia identity: the backup mover
/// (`snapshot::build::resolve_identity_for`), the policy reconciler's
/// `config_identity` / `config_identity_for_path` / `resolve_config_identity`,
/// the verification reconciler's `verify_identity`, and the webhook's
/// `identity_collision::resolve_policy_identity`. Each of them used to re-derive
/// the path inline from `sources.first()`'s `pvc`/`nfs` — a pattern that is
/// *correct only for the two source kinds that existed when it was written*.
///
/// A `stream` source has neither a `pvc` nor an `nfs`, so five of the six
/// resolved a PATHLESS (or `/data`) identity while the backup side recorded
/// `/stream/<fileName>`. Every consequence was silent: a `fromPolicy` `Restore`
/// looked for `user@host:/data` and reported `SnapshotNotFound`; quick
/// verification verified a path with no manifests and **exited 0**; the
/// collision webhook collapsed every stream policy onto one pathless identity,
/// raising false collisions and missing real ones; and `PolicyIdentity::owns`
/// compares source paths field-by-field, so a discovered stream snapshot could
/// never be adopted.
///
/// Routing every site through here — and removing the raw `pvc`/`nfs` pieces
/// from [`crate::IdentityInputs`], so no caller *can* re-derive a path — makes a
/// seventh site structurally unable to drift.
///
/// # Semantics
///
/// Exactly [`EffectiveSource::kopia_source_path`] under the governing source's
/// [`strategy_for`], which is byte-identical to the old inline derivation for
/// every `pvc`/`nfs`/selector/override shape and additionally correct for
/// `stream`. `Ok(None)` is kopia's identity-only `username@hostname` form:
/// a selector source with no fan-out pin, or a **zero-source** legacy policy,
/// which is deliberately tolerated rather than turned into a terminal error
/// (admission forbids it; a hand-patched object may still carry it, and a
/// working restore must not break on upgrade).
pub fn identity_source_path(
    policy: &SnapshotPolicy,
    pin: Option<&SnapshotSourceRef>,
) -> Result<Option<String>, ValidationError> {
    identity_source_path_in(
        &policy.spec.sources,
        &policy.namespace().unwrap_or_default(),
        &policy.name_any(),
        pin,
    )
}

/// The kopia source path ONE policy source records, by index — the per-source
/// form of [`identity_source_path`], for the `status.resolved.sources[]` mirror.
///
/// Same derivation, so a human reading status sees exactly what kopia stores:
/// `/pvc/<name>`, the NFS export path, `/stream/<fileName>`, or an explicit
/// `sourcePathOverride`. `None` only for a selector source, whose path is
/// per-member and therefore not a property of the source alone.
pub fn source_kopia_path(source: &Source, index: usize, policy_namespace: &str) -> Option<String> {
    let eff = EffectiveSource {
        index,
        pvc: source.pvc.as_ref().map(|p| PvcTargetRef {
            // A non-selector `pvc:` source is always same-namespace.
            namespace: policy_namespace.to_string(),
            name: p.name.clone(),
        }),
        nfs_path: source.nfs.as_ref().map(|n| n.path.clone()),
        stream: source.stream.clone(),
        source_path_override: source.source_path_override.clone(),
        read_only: snapshot_policy::source_read_only(source),
    };
    eff.kopia_source_path(strategy_for(source))
}

/// [`identity_source_path`] over a bare `sources[]` (the webhook's spec-only shape).
pub fn identity_source_path_in(
    sources: &[Source],
    policy_namespace: &str,
    policy_name: &str,
    pin: Option<&SnapshotSourceRef>,
) -> Result<Option<String>, ValidationError> {
    // Zero-source legacy tolerance, checked BEFORE `effective_source_in` so it
    // stays a pathless identity rather than the out-of-range error. A pin on a
    // zero-source policy is still the real error it has always been.
    if sources.is_empty() && pin.is_none() {
        return Ok(None);
    }
    let eff = effective_source_in(sources, policy_namespace, policy_name, pin)?;
    let strategy = sources.get(eff.index).map(strategy_for).unwrap_or_default();
    Ok(eff.kopia_source_path(strategy))
}

/// The `sourcePathStrategy` governing a source.
///
/// Deliberately only consulted for **selector-expanded** sources. A plain
/// `pvc:` source keeps `/pvc/<name>` unconditionally: changing the path of an
/// existing single-PVC policy would re-identify its kopia source and orphan
/// every manifest it has ever taken.
pub fn strategy_for(source: &Source) -> SourcePathStrategy {
    if source.pvc_selector.is_some() {
        source
            .source_path_strategy
            .unwrap_or(SourcePathStrategy::PvcName)
    } else {
        SourcePathStrategy::PvcName
    }
}
