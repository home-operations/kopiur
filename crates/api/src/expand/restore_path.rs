//! The restore side: which member path fills THIS pvc (#443).

use crate::error::ValidationError;
use crate::expand::*;
use crate::snapshot::PvcTargetRef;
use crate::snapshot_policy::SnapshotPolicy;
use crate::snapshot_policy::{self, Source, SourcePathStrategy};
use kube::ResourceExt;

/// Where a restore's kopia source path came from — the result of
/// [`restore_source_path`].
///
/// The provenance is kept (rather than collapsed to an `Option<String>`) because
/// the three cases mean different things to a human reading `status`, and to the
/// reconciler: an [`Override`](Self::Override) is what the user asked for and is
/// never second-guessed; a [`PolicySource`](Self::PolicySource) reproduces the
/// pre-#443 behavior byte-for-byte; and a
/// [`DerivedFromTarget`](Self::DerivedFromTarget) is the new per-PVC derivation
/// that makes a fan-out restore read the right member.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RestoreSourcePath {
    /// `source.fromPolicy.sourcePath` — the user named the path explicitly.
    Override(String),
    /// The governing plain (`pvc:`/`nfs`) source's own path.
    ///
    /// `None` is the identity-only form (kopia `username@hostname`, matching any
    /// path): a policy with **zero** sources, which admission forbids but a
    /// hand-patched legacy object may still carry. Tolerated exactly as
    /// `config_identity` tolerates it — a working restore must not become a
    /// terminal error on an upgrade.
    PolicySource(Option<String>),
    /// The selector `sourcePathStrategy` applied to the PVC being restored — the
    /// same code path the backup used, so the strings cannot drift.
    DerivedFromTarget(String),
}

impl RestoreSourcePath {
    /// The path to filter kopia snapshots by, if any. Exhaustive.
    pub fn path(&self) -> Option<&str> {
        match self {
            Self::Override(p) | Self::DerivedFromTarget(p) => Some(p),
            Self::PolicySource(p) => p.as_deref(),
        }
    }

    /// Consume into the owned path, if any. Exhaustive.
    pub fn into_path(self) -> Option<String> {
        match self {
            Self::Override(p) | Self::DerivedFromTarget(p) => Some(p),
            Self::PolicySource(p) => p,
        }
    }
}

/// A total classification of one `SnapshotPolicy` source, **for the restore-path
/// derivation only**.
///
/// Deliberately a DIFFERENT type from the wire-form resolver
/// [`snapshot_policy::SourceShape`](crate::snapshot_policy::SourceShape), which
/// answers "which one of the mutually-exclusive keys is set?" and borrows each
/// form's whole sub-object for the backup side. This one answers the narrower
/// restore question "can this source's path be derived from the target PVC?",
/// so it carries only the fields that decision needs and adds an `Invalid` arm
/// the wire-form resolver reports as an error instead. Keep the two in step:
/// every form added there needs an arm here.
///
/// The point of the enum is that "not a selector" is not one thing: a plain
/// `pvc:` source can match the restore target by NAME (and then contributes its
/// own path, override included), while `nfs`, `stream` and a malformed source
/// contribute nothing at all. Matched exhaustively, so a fifth source shape has
/// to decide what it means for a restore before it compiles.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) enum SourceShape<'a> {
    /// A plain `pvc:` source, with the PVC name it addresses (always in the
    /// policy's own namespace).
    Pvc { name: &'a str },
    /// A `pvcSelector` source: the knobs that decide each member's path.
    Selector {
        /// The strategy this selector derives member paths with.
        strategy: SourcePathStrategy,
        /// A `sourcePathOverride` that would apply to EVERY member — which is
        /// exactly what makes the selector non-per-PVC.
        source_path_override: Option<&'a str>,
    },
    /// An `nfs` export: never addressed by a PVC target.
    Nfs,
    /// A `stream` source: its bytes come from a command's stdout and its kopia
    /// path is `/stream/<fileName>`, which no PVC target can derive. Never
    /// addressed by a PVC target, exactly like [`SourceShape::Nfs`] — but named
    /// rather than folded into [`SourceShape::Invalid`], because a stream source
    /// is perfectly VALID and reporting it as malformed would send a future
    /// reader hunting a spec bug that isn't there.
    Stream,
    /// The source is not a singular, recognized wire form: none of
    /// `pvc`/`pvcSelector`/`nfs`/`stream` is set, or several are — i.e. exactly the
    /// cases [`snapshot_policy::source_shape`] reports as a
    /// [`ValidationError`]. Admission (the CRD's own CEL rule AND the webhook)
    /// forbids both; a hand-patched object, or one written against an older CRD
    /// schema, may carry either.
    ///
    /// Contributes nothing to a derivation, and fails the derivation CLOSED when it is
    /// the governing source — see [`restore_source_path`] step (3). Guessing which of
    /// several set forms "wins" is how a malformed policy came to resolve a real path
    /// holding ANOTHER volume's data.
    Invalid,
}

/// Classify one source. Pure and total.
///
/// **Driven off [`snapshot_policy::source_shape`], not off the raw `Option` fields.**
/// That is what makes the two classifiers compile-coupled: a fifth wire form adds a
/// [`snapshot_policy::SourceShape`] variant, this `match` stops being exhaustive, and
/// the build fails until someone decides what the new form means for a restore. The
/// old `match (&source.pvc, &source.nfs, &source.stream)` could not do that — a fifth
/// `Source` FIELD simply folded into [`SourceShape::Invalid`], which
/// [`restore_source_path`] then answered for by accident. (A hardcoded list in a test
/// cannot close that gap either: the test's inputs would just never name the new form.)
///
/// A malformed source — no form set, or several — becomes [`SourceShape::Invalid`]
/// rather than whichever field an ad-hoc precedence happened to check first.
pub(super) fn source_shape(source: &Source) -> SourceShape<'_> {
    match snapshot_policy::source_shape(source) {
        Ok(snapshot_policy::SourceShape::PvcSelector(_)) => SourceShape::Selector {
            strategy: strategy_for(source),
            source_path_override: source.source_path_override.as_deref(),
        },
        Ok(snapshot_policy::SourceShape::Pvc(p)) => SourceShape::Pvc { name: &p.name },
        Ok(snapshot_policy::SourceShape::Nfs(_)) => SourceShape::Nfs,
        Ok(snapshot_policy::SourceShape::Stream(_)) => SourceShape::Stream,
        // Nothing set, or several set. Either way there is no honest answer, and
        // `restore_source_path` step (3) fails closed rather than deriving from it.
        Err(_) => SourceShape::Invalid,
    }
}

/// The kopia source path a restore of `target` should read from `policy` (#443).
///
/// This is the cross-volume fix. `RestoreSelector.source_path: None` becomes the
/// kopia filter `username@hostname:` — an EMPTY path, which matches every member
/// path of a selector policy — so before this, restoring one PVC of a multi-PVC
/// policy took the newest snapshot of *any* member and could fill a volume with
/// another volume's data.
///
/// The rule, in order:
///
/// 1. `override_` (`source.fromPolicy.sourcePath`) wins outright.
/// 2. A plain `pvc:` source addressing EXACTLY this target (same name, same
///    namespace) ⇒ that source's own path. An exact match beats every
///    derivation AND the first-source fallback.
/// 3. The policy has **no selector sources** ⇒ [`RestoreSourcePath::PolicySource`]
///    of `sources[0]`'s own path — byte-identical to what `config_identity` +
///    `resolve_identity` produced before this function existed, for the plain
///    `pvc:`, `nfs` and `sourcePathOverride` shapes alike (and `None` for a
///    zero-source legacy object).
/// 4. Every selector source agrees on `(sourcePathStrategy, sourcePathOverride)`
///    **and that override is `None`** ⇒
///    [`RestoreSourcePath::DerivedFromTarget`], built through
///    [`EffectiveSource::kopia_source_path`] — the same call the backup side
///    makes, so the two strings cannot drift.
/// 5. Anything else ⇒ a named error telling the user to set
///    `fromPolicy.sourcePath`.
///
/// **(2) is deliberately ahead of (3).** Validation admits N plain `pvc:`
/// sources on one policy (`validate::snapshot` only requires "at least one"),
/// but today only the FIRST is ever captured: [`expand_sources`] returns `None`
/// unless some source carries a `pvcSelector`, so a selector-free policy mints
/// one unpinned child and `effective_source(policy, None)` resolves index 0.
/// (A pre-existing backup-side limitation, tracked separately — not something
/// this function can fix.) That is precisely why the fallback must not answer
/// for every target: `sources: [pvc: a, pvc: b]` restoring into PVC `b` used to
/// resolve `/pvc/a`, a path that is real but holds ANOTHER volume's data, and
/// filled `b` with it under a green `Completed`. With the exact match first, `b`
/// resolves `/pvc/b` — never written — so the restore fails honestly with
/// `SnapshotNotFound`, or comes up empty under `Continue`. The same applies to
/// `[nfs, pvc: a]` restoring `a`, which used to read the NFS export path.
///
/// Putting the exact match first is byte-identical for every SINGLE-source
/// shape: a lone plain `pvc:` source whose name equals the target builds the
/// same `EffectiveSource` (same index, same `PvcTargetRef`, same override, same
/// strategy — `strategy_for` is `PvcName` for any non-selector source) and so
/// the same string; an `nfs` source, a differently-named target and a
/// cross-namespace target all miss (2) and fall through to (3) untouched.
///
/// **A target matching NO plain source still falls back to `sources[0]`** under
/// (3) — e.g. `[pvc: a, pvc: b]` restoring into a PVC named `c` reads `/pvc/a`.
/// That is deliberate, not an oversight: it is the pre-#443 answer, it is what
/// makes "restore this policy's data into a differently-named scratch volume"
/// keep working, and (5) is reserved for the shapes where a path genuinely
/// cannot be derived (disagreeing selectors, a flattening selector override) —
/// not for a multi-source policy where `sources[0]` is a defined, if arbitrary,
/// answer. Set `fromPolicy.sourcePath` to name the member you want.
///
/// A selector carrying `sourcePathOverride: Some(o)` is deliberately NOT
/// per-PVC: `kopia_source_path` returns the override before it ever looks at the
/// PVC, so every member was backed up under the one path `o` and no derivation
/// can tell them apart. That falls to (5) rather than silently returning `o`,
/// because "which member is this?" genuinely has no answer.
///
/// Matching is by **strategy rule, not by claimant labels**: a `target.pvc` has
/// no labels to match against, and a claimant's labels may have changed since the
/// backup was taken. This function is therefore pure over the policy + target
/// alone.
///
/// The namespace in `target` is the TARGET's namespace. For a cross-namespace
/// `target.pvcRef` under a `pvcNamespacedName` strategy that derives
/// `/pvc/<target-ns>/<name>`, which may be a path the repository never saw — use
/// the override there.
///
/// ```
/// # use kopiur_api::expand::{restore_source_path, RestoreSourcePath};
/// # use kopiur_api::snapshot::PvcTargetRef;
/// # use kopiur_api::SnapshotPolicy;
/// let policy: SnapshotPolicy = serde_json::from_value(serde_json::json!({
///     "apiVersion": "kopiur.home-operations.com/v1alpha1",
///     "kind": "SnapshotPolicy",
///     "metadata": { "name": "app", "namespace": "db" },
///     "spec": {
///         "repository": { "name": "r" },
///         "sources": [{
///             "pvcSelector": { "matchLabels": { "app": "web" } },
///             "sourcePathStrategy": "PvcName",
///         }],
///     },
/// }))
/// .unwrap();
/// let target = PvcTargetRef { namespace: "db".into(), name: "data-1".into() };
/// assert_eq!(
///     restore_source_path(&policy, None, &target).unwrap(),
///     RestoreSourcePath::DerivedFromTarget("/pvc/data-1".into())
/// );
/// ```
pub fn restore_source_path(
    policy: &SnapshotPolicy,
    override_: Option<&str>,
    target: &PvcTargetRef,
) -> Result<RestoreSourcePath, ValidationError> {
    // (1) An explicit override is never second-guessed.
    if let Some(o) = override_ {
        return Ok(RestoreSourcePath::Override(o.to_string()));
    }

    let policy_ns = policy.namespace().unwrap_or_default();
    let shapes: Vec<SourceShape<'_>> = policy.spec.sources.iter().map(source_shape).collect();

    // (2) An exact plain-`pvc:` match, BEFORE the first-source fallback: a policy
    // may carry several plain `pvc:` sources, and `sources[0]` would then be
    // another volume's path — wrong-but-real data, rather than the honest
    // `SnapshotNotFound` the unwritten path yields. Same namespace is required:
    // a plain source always addresses the POLICY's namespace, so a same-named
    // PVC in another namespace is a different volume.
    if policy_ns == target.namespace
        && let Some(index) = shapes.iter().position(|s| match s {
            SourceShape::Pvc { name } => *name == target.name,
            SourceShape::Selector { .. }
            | SourceShape::Nfs
            | SourceShape::Stream
            | SourceShape::Invalid => false,
        })
    {
        let source = &policy.spec.sources[index];
        let eff = EffectiveSource {
            index,
            pvc: Some(target.clone()),
            nfs_path: None,
            // Matched by its own plain `pvc:` source, so PVC-shaped by construction.
            stream: None,
            source_path_override: source.source_path_override.clone(),
            read_only: snapshot_policy::source_read_only(source),
        };
        return Ok(RestoreSourcePath::PolicySource(
            eff.kopia_source_path(strategy_for(source)),
        ));
    }

    // (3) No selector anywhere: the pre-#443 answer, verbatim (including the
    // zero-source legacy tolerance, where `sources.first()` is `None`). Reached
    // only when (2) did not match, so a target that names one of the policy's
    // plain sources never lands here.
    let has_selector = shapes
        .iter()
        .any(|s| matches!(s, SourceShape::Selector { .. }));
    if !has_selector {
        let Some(first) = policy.spec.sources.first() else {
            return Ok(RestoreSourcePath::PolicySource(None));
        };
        // …but only when `sources[0]` is a source this build can classify. A
        // MALFORMED governing source is the #451 failure mode reached from the
        // other end: it is not a selector, so it lands here, and
        // `effective_source` hands back an all-`None` source whose
        // `kopia_source_path` is `None` — the PATHLESS identity `user@host:`,
        // which kopia reads as a relative filesystem path and matches against
        // EVERY member of the repository. A multi-set source (say `pvc` beside
        // `pvcSelector`) was worse still under the old field-order precedence:
        // it answered with `sources[0]`'s own `/pvc/<name>`, a real path holding
        // another volume's data, under a green `Completed`. Fail closed instead.
        //
        // Deliberately scoped to the GOVERNING source, not to any source: a
        // malformed sibling alongside a working selector is irrelevant to (4)'s
        // derivation and must not break a restore that has an honest answer
        // (`restore_path_ignores_nfs_and_malformed_siblings_of_a_selector`). And
        // a ZERO-source legacy policy keeps its tolerance above — it has no
        // source to be malformed.
        if shapes.first() == Some(&SourceShape::Invalid) {
            return Err(malformed_source_path(policy));
        }
        let eff = effective_source(policy, None)?;
        return Ok(RestoreSourcePath::PolicySource(
            eff.kopia_source_path(strategy_for(first)),
        ));
    }

    // (4) Every selector agrees, and none of them flattens its members onto one
    // shared path.
    let mut agreed: Option<(SourcePathStrategy, Option<&str>)> = None;
    for shape in &shapes {
        let (strategy, over) = match shape {
            SourceShape::Selector {
                strategy,
                source_path_override,
            } => (*strategy, *source_path_override),
            SourceShape::Pvc { .. }
            | SourceShape::Nfs
            | SourceShape::Stream
            | SourceShape::Invalid => continue,
        };
        match agreed {
            None => agreed = Some((strategy, over)),
            Some(prev) if prev == (strategy, over) => {}
            Some(_) => return Err(ambiguous_source_path(policy)),
        }
    }
    match agreed {
        Some((strategy, None)) => {
            let eff = EffectiveSource {
                // The index is inert here: the path comes from the target PVC and
                // the agreed strategy, not from the source's own `pvc`/`nfs`.
                index: 0,
                pvc: Some(target.clone()),
                nfs_path: None,
                // A selector-derived path is PVC-shaped; a stream source never
                // participates in a selector derivation.
                stream: None,
                source_path_override: None,
                read_only: true,
            };
            // A PVC-bearing `EffectiveSource` with no override always yields a
            // path, so the `None` arm is unreachable — but returning the fail-
            // closed error rather than unwrapping keeps the function total.
            eff.kopia_source_path(strategy)
                .map(RestoreSourcePath::DerivedFromTarget)
                .ok_or_else(|| ambiguous_source_path(policy))
        }
        // (5) A shared `sourcePathOverride`, or (defensively) no selector at all
        // after the `has_selector` check.
        Some((_, Some(_))) | None => Err(ambiguous_source_path(policy)),
    }
}

/// The fail-closed error for the malformed-governing-source case of
/// [`restore_source_path`] step (3): the source does not set exactly one of the four
/// forms, so no path can be derived from it — what / why / fix.
fn malformed_source_path(policy: &SnapshotPolicy) -> ValidationError {
    ValidationError::InvalidFieldValue {
        field: "spec.source.fromPolicy.sourcePath".to_string(),
        reason: format!(
            "SnapshotPolicy `{}` has a source that does not set exactly one of \
             pvc/pvcSelector/nfs/stream, so the path to restore is unknown. Fix: repair the \
             policy's sources[], or set source.fromPolicy.sourcePath",
            policy.name_any()
        ),
    }
}

/// The fail-closed error for (5) of [`restore_source_path`] — what / why / fix.
fn ambiguous_source_path(policy: &SnapshotPolicy) -> ValidationError {
    ValidationError::InvalidFieldValue {
        field: "spec.source.fromPolicy.sourcePath".to_string(),
        reason: format!(
            "SnapshotPolicy `{}` selector sources have no single per-PVC path (they differ in \
             sourcePathStrategy/sourcePathOverride, or share one sourcePathOverride), so \
             kopiur cannot tell which volume to restore. Fix: set source.fromPolicy.sourcePath \
             (e.g. /pvc/<name>)",
            policy.name_any()
        ),
    }
}
