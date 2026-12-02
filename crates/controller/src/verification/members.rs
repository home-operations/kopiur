//! The #456 (repository x member) verify grid: per-member tags and the
//! verification members a policy fans out to, mirroring the backup side.

use crate::context::Context;
use crate::error::Result;
use kopiur_api::SnapshotPolicy;
use std::collections::{BTreeMap, BTreeSet};

// --- #456: the (repository x member) verify grid -----------------------------

/// How many hex chars of [`crate::naming::wide_hash`] the member tag keeps —
/// **12, i.e. 48 bits**, and the width is a calculation, not a convention.
///
/// This tag names the verify Job (`-m<tag>`), rides
/// [`VERIFY_MEMBER_LABEL`](crate::consts::VERIFY_MEMBER_LABEL), and keys `status.verificationStamps`, so two
/// members that share one tag share one Job, one single-flight slot and one
/// stamp — see [`member_tag`] for why that is a false "verified". The
/// population is up to the 400-member fan-out cap
/// (`snapshot_schedule::FANOUT_CAP`), and birthday collisions grow with its
/// SQUARE: `400*399/2 = 79 800` pairs. At the 24 bits an earlier 6-hex tag
/// carried — copied from [`crate::naming::repo_tag6`], which disambiguates ≤8
/// repositories, so its budget did not transfer — that is `79800 / 2^24 ≈
/// 5e-3`, i.e. about one policy in two hundred. At 48 bits it is
/// `79800 / 2^48 ≈ 3e-10`, which is what makes [`verify_members`]' refusal a
/// tripwire rather than an operational hazard.
///
/// Job-name budget: the tag is spliced into a suffix bounded at 38 bytes, which
/// keeps [`verify_job_name`](super::verify_job_name) within 52 and its `rsplit_once("-vfy-")` parse
/// total. See that function.
pub(super) const MEMBER_TAG_HEX: usize = 12;

/// The stable 12-hex (48-bit) per-member tag: [`crate::naming::wide_hash`] over
/// the member's DERIVED kopia source path, truncated to `MEMBER_TAG_HEX` —
/// label-safe where the raw `/pvc/<name>` path (slashes) is not. Keyed on the
/// PATH rather than the PVC name so it is stable under `sourcePathStrategy`
/// (two same-named PVCs in different namespaces get different tags exactly when
/// they get different paths).
///
/// **A collision is a false "verified", which is why the width is derived and
/// the collision is still checked.** The tag names the Job, so member B's
/// `get_opt(<job name>)` would FIND member A's Job, take it for its own work in
/// flight and sleep to the next slot; the one stamp A writes is then read for
/// BOTH cells, the fold completes, `lastVerified` advances — and B's volume is
/// never verified in any tier, ever. [`verify_members`] therefore REFUSES a
/// collision rather than coalescing, mirroring
/// [`kopiur_api::expand::expand_sources`]' loud refusal of a duplicate member
/// path on the backup side.
pub fn member_tag(source_path: &str) -> String {
    crate::naming::wide_hash(source_path)
        .chars()
        .take(MEMBER_TAG_HEX)
        .collect()
}

/// One member of a policy's verification fan-out (#456): the single kopia
/// source path one verify run covers.
///
/// A `pvcSelector` policy has **N** of these — one per matched PVC — because
/// the backup side minted one kopia source per matched PVC. Verifying such a
/// policy as ONE run resolved a PATHLESS identity (`user@host:`), which kopia's
/// `ParseSourceInfo` then treats as a relative filesystem path: deep verify
/// failed with `deep verify found no snapshot to restore for source path ""`
/// and, worse, **quick verify matched zero manifests and exited 0** — a silent
/// false pass that still stamped `lastVerified`. That is #456.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VerifyMember {
    /// The DERIVED kopia source path this member verifies, passed to the
    /// identity kernel as a `sourcePathOverride` so it is used VERBATIM — the
    /// same thing the backup did when it wrote the snapshot.
    ///
    /// `None` means "derive the path the way the pre-#456 verify did": the
    /// governing source's own `pvc`/`nfs`/`sourcePathOverride`. That is the
    /// only shape a non-selector policy ever takes, and it keeps a zero-source
    /// legacy policy's PATHLESS identity byte-for-byte.
    pub source_path: Option<String>,
    /// The stable 12-hex member tag ([`member_tag`]), `Some` for **every**
    /// member of a `pvcSelector` policy — including a selector that currently
    /// matches exactly ONE PVC — and `None` only for a non-selector policy.
    ///
    /// A one-member selector policy is deliberately NOT collapsed to `None`.
    /// Its byte-identity to a pre-#456 operator is already gone (a different
    /// identity source path is the entire fix), and keeping it in flat mode
    /// would leave the pre-#456 false-pass `status.lastVerified` in place as
    /// both a displayed lie AND, via `verify_cell_anchor`, the anchor that
    /// defers the first REAL verification by up to a full period of the
    /// coarsest due tier — a month, for a monthly deep drill. Stamps-map mode
    /// gets that value cleared on the first reconcile with no new state, and it
    /// also means growing the selector 1 -> 2 no longer discards the verified
    /// member's real result. Job-name continuity is moot here: the legacy
    /// unlabelled in-flight Job blocks the new name anyway
    /// ([`job_blocks_cell`](super::job_blocks_cell)).
    pub member_tag: Option<String>,
}

/// **Pure.** The verification members of `policy`, mirroring EXACTLY what the
/// backup side mints.
///
/// The mirror is [`kopiur_api::expand::expand_sources`]: a policy that mixes a
/// plain `pvc:` source with a `pvcSelector` source backs up **only the selector
/// members** (`expand_sources` skips non-selector sources once any selector
/// exists), so verification must too. Returning the union instead would derive
/// a path the repository has no snapshot for and fail the whole policy.
///
/// Built on `EffectiveSource::kopia_source_path` + `strategy_for` — the
/// same two functions `expand_sources` uses — and deliberately NOT on
/// [`kopiur_api::expand::ExpandedMember::name`]: that name carries a 63-char
/// bound that can error, and verification mints no child CRs, so it needs no
/// name.
///
/// * no selector source ⇒ exactly one member, `source_path: None`,
///   `member_tag: None` (the pre-#456 identity, verbatim);
/// * a selector matching nothing ⇒ an EMPTY Vec, mirroring
///   `SlotMintPlan::NothingMatched`. The caller warns, spawns nothing and
///   stamps nothing — never a pathless run that false-passes;
/// * a selector matching exactly ONE PVC still gets a `member_tag`. See
///   [`VerifyMember::member_tag`] for why that shape is not collapsed.
///
/// **Fallible for exactly one reason:** two DISTINCT member paths whose
/// [`member_tag`]s collide. Deduping by path (below) cannot catch that, and the
/// consequence is the #456 lie reintroduced — one Job, one single-flight slot
/// and one stamp shared by two members, with `lastVerified` advancing for a
/// volume nothing ever read. `tag_members` refuses instead, the way
/// `expand_sources` refuses a duplicate member path on the backup side. The
/// tag is 48 bits wide precisely so this is unreachable in practice
/// (`MEMBER_TAG_HEX`).
pub fn verify_members(
    policy: &SnapshotPolicy,
    matched: &BTreeMap<usize, Vec<kopiur_api::snapshot::PvcTargetRef>>,
) -> Result<Vec<VerifyMember>> {
    use kopiur_api::expand::{EffectiveSource, strategy_for};
    if !policy.spec.sources.iter().any(|s| s.pvc_selector.is_some()) {
        return Ok(vec![VerifyMember {
            source_path: None,
            member_tag: None,
        }]);
    }
    let mut seen: BTreeSet<String> = BTreeSet::new();
    let mut paths: Vec<String> = Vec::new();
    for (index, source) in policy.spec.sources.iter().enumerate() {
        if source.pvc_selector.is_none() {
            continue;
        }
        let strategy = strategy_for(source);
        for target in matched.get(&index).into_iter().flatten() {
            let eff = EffectiveSource {
                index,
                pvc: Some(target.clone()),
                nfs_path: None,
                // Structurally None, not a default: the loop above `continue`s
                // unless `source.pvc_selector.is_some()`, so only PVC-selector
                // members reach this literal. A `stream` source yields its one
                // member through the no-selector early return instead (#451).
                stream: None,
                source_path_override: source.source_path_override.clone(),
                read_only: kopiur_api::snapshot_policy::source_read_only(source),
            };
            // `/data` is not a guess, it is the byte-for-byte mirror of
            // `expand_sources`' own fallback for this case, so verification
            // looks exactly where the backup wrote. A silent `continue` here
            // would drop a member from a COVERAGE calculation, which is the
            // wrong default even for a branch a PVC-bearing `EffectiveSource`
            // cannot currently reach.
            let path = eff
                .kopia_source_path(strategy)
                .unwrap_or_else(|| "/data".to_string());
            // Two selector sources landing on one path is a configuration error
            // `expand_sources` REFUSES; verification only ever reads, so it
            // degrades to verifying that one path once rather than parking the
            // policy on a fault the backup side already reports.
            if !seen.insert(path.clone()) {
                continue;
            }
            paths.push(path);
        }
    }
    tag_members(paths, member_tag)
}

/// **Pure.** Tag every DERIVED member path, refusing loudly when two DISTINCT
/// paths land on one tag.
///
/// The caller has already deduped by path, so a clash here is a genuine
/// [`member_tag`] hash collision — and a hash collision is the one input this
/// design cannot absorb: the tag is the Job name, the single-flight key and the
/// stamp key at once, so coalescing two members means one of them is reported
/// verified without being read. Refusing parks the policy's reconcile with a
/// Warning Event (`Error::Invariant` is `Structural`, so it holds on the slow
/// 300 s cadence rather than hot-looping) and names both paths plus the remedy.
/// That mirrors [`kopiur_api::expand::expand_sources`], which refuses a
/// duplicate member path rather than backing up one of two volumes.
///
/// `tag` is a parameter *only* so the refusal is testable: exhibiting a real
/// 48-bit [`member_tag`] collision in a unit test is computationally
/// infeasible, which is the entire point of the width — so
/// [`tests::a_member_tag_collision_is_refused_never_coalesced`] drives this
/// with a degenerate tagger.
pub(super) fn tag_members<F>(paths: Vec<String>, tag: F) -> Result<Vec<VerifyMember>>
where
    F: Fn(&str) -> String,
{
    let mut by_tag: BTreeMap<String, String> = BTreeMap::new();
    let mut members: Vec<VerifyMember> = Vec::with_capacity(paths.len());
    for path in paths {
        let t = tag(&path);
        if let Some(other) = by_tag.insert(t.clone(), path.clone()) {
            return Err(crate::error::Error::Invariant(format!(
                "verification refused: `{other}` and `{path}` share the member tag `{t}`, so \
                 one would never be verified. Fix: rename one of the two \
                 PersistentVolumeClaims, or split the pvcSelector across two SnapshotPolicies."
            )));
        }
        members.push(VerifyMember {
            member_tag: Some(t),
            source_path: Some(path),
        });
    }
    Ok(members)
}

/// Thin IO over [`verify_members`]: one `match_pvcs` LIST per **reconcile**
/// (never per repository — `verify_step` runs once per repository and would
/// otherwise multiply the LIST by the repository count).
///
/// The LIST is skipped entirely for a policy with no `pvcSelector` source:
/// `crate::expand::match_pvcs` iterates sources and `continue`s past every
/// non-selector one, so it performs no cluster IO there.
pub async fn resolve_verify_members(
    ctx: &Context,
    policy: &SnapshotPolicy,
) -> Result<Vec<VerifyMember>> {
    let matched = crate::expand::match_pvcs(&ctx.client, policy).await?;
    verify_members(policy, &matched)
}
