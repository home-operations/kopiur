//! Expansion: minting the per-member `Snapshot`s for one policy source.

use std::collections::BTreeMap;

use super::naming::MAX_CHILD_NAME;
use crate::error::ValidationError;
use crate::expand::*;
use crate::naming::short_hash;
use crate::recorded::truncate_utf8;
use crate::snapshot::{PvcTargetRef, SnapshotSourceGroup, SnapshotSourceRef, SnapshotSourceTarget};
use crate::snapshot_policy::SnapshotPolicy;
use crate::snapshot_policy::{self};
use kube::ResourceExt;

/// One member of an expanded selector: the child's name and the `spec.source`
/// to stamp on it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ExpandedMember {
    /// Deterministic child `Snapshot` name.
    pub name: String,
    /// The pin recording which PVC this child covers.
    pub source: SnapshotSourceRef,
}

/// The shared `VolumeGroupSnapshot` name for one expansion in one namespace.
///
/// Derived from the per-invocation base name, NOT from any one member: every
/// member must compute the identical name without talking to its siblings,
/// which is what makes their racing server-side-applies converge on one object
/// instead of N.
///
/// Bounded to 63 chars for the same reason child names are — see
/// [`fanout_child_name`].
/// `repo_key` adds the repository dimension for multi-repo fan-out — one
/// VolumeGroupSnapshot per (repository, slot), because each repo's members are
/// an independent capture wave (independent-captures semantics: the N groups
/// are N separate point-in-time CSI snapshots, at N× the CSI quota/load).
/// Existing callers pass `None` and get the byte-identical legacy name.
pub fn group_name(
    base: &str,
    namespace: &str,
    source_index: usize,
    repo_key: Option<&str>,
) -> String {
    let suffix = "-grp";
    // The SOURCE INDEX is part of the key, not just the namespace. Two selector
    // sources in one policy have DIFFERENT label selectors, and
    // `resolve_group_stage` builds the VolumeGroupSnapshot's `source.selector`
    // from `sources[sourceIndex]`. Sharing a name across them would have the two
    // members force-SSA conflicting selectors onto one object, so the loser's
    // PVC is never captured and it fails with `GroupMemberMissing`.
    let tag = match repo_key {
        None => short_hash(&format!("{namespace}#{source_index}")),
        Some(k) => short_hash(&format!("{namespace}#{source_index}#{k}")),
    };
    let room = MAX_CHILD_NAME - suffix.len() - tag.len() - 1;
    format!("{}-{tag}{suffix}", truncate_utf8(base, room))
        .trim_matches('-')
        .to_string()
}

/// One `Snapshot` to mint for a slot/invocation: its deterministic name, the
/// source pin (for a `pvcSelector` member) and the repository pin (for a
/// multi-repo fan-out child, NORMALIZED via
/// [`normalized_repository_ref`](crate::common::normalized_repository_ref)).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MintCell {
    /// Deterministic child `Snapshot` name.
    pub name: String,
    /// The `spec.source` pin recording which PVC this child covers.
    pub source: Option<SnapshotSourceRef>,
    /// The `spec.repository` pin recording which repository this child targets
    /// (multi-repo fan-out only; `None` keeps the legacy unpinned wire).
    pub repository: Option<crate::common::RepositoryRef>,
}

/// **Pure.** Cross one policy's expanded source members with its repository
/// dimension (#368) into the exact set of `Snapshot`s to mint for one slot or
/// one `snapshot now` invocation. Lives here so the `SnapshotSchedule`
/// reconciler and `kubectl kopiur snapshot now` mint byte-identical sets — a
/// divergence would give the same recipe different children depending on who
/// fired it.
///
/// * Single-repo policy: byte-identical to the pre-multi-repo behavior — the
///   bare `base_name` child (no pins) for a selector-less recipe, or one
///   unpinned per-member child.
/// * Multi-repo policy: one child per (member × repository), named via
///   [`fanout_child_name_for`] with the repo dimension, `spec.repository`
///   stamped NORMALIZED; a grouped member's shared `VolumeGroupSnapshot` name
///   is re-derived PER REPOSITORY ([`group_name`] with the repo key) — each
///   repo's members are an independent capture wave, so N repos = N groups.
///
/// `members: Some(vec![])` (a selector that matched nothing) yields no cells —
/// the caller warns, as before.
pub fn mint_cells(
    policy: &SnapshotPolicy,
    base_name: &str,
    members: Option<Vec<ExpandedMember>>,
) -> Vec<MintCell> {
    use crate::common::{normalized_repository_ref, repo_key};
    let policy_ns = policy.namespace().unwrap_or_default();
    let repos: Option<Vec<&crate::common::RepositoryRef>> =
        crate::snapshot_policy::is_multi_repo(&policy.spec)
            .then(|| policy.spec.repositories.iter().collect());
    match (members, repos) {
        // Single-repo, no selector: the legacy bare child.
        (None, None) => vec![MintCell {
            name: base_name.to_string(),
            source: None,
            repository: None,
        }],
        // Single-repo selector fan-out: unpinned members, byte-identical.
        (Some(members), None) => members
            .into_iter()
            .map(|m| MintCell {
                name: m.name,
                source: Some(m.source),
                repository: None,
            })
            .collect(),
        // Multi-repo, no selector: one child per repository.
        (None, Some(repos)) => repos
            .into_iter()
            .map(|r| MintCell {
                name: fanout_child_name_for(base_name, &policy_ns, None, Some(r)),
                source: None,
                repository: Some(normalized_repository_ref(r, &policy_ns)),
            })
            .collect(),
        // Multi-repo selector fan-out: members × repositories.
        (Some(members), Some(repos)) => members
            .iter()
            .flat_map(|m| {
                let policy_ns = policy_ns.clone();
                let target = match &m.source.target {
                    SnapshotSourceTarget::Pvc(t) => t.clone(),
                };
                repos.iter().map(move |r| {
                    let rkey = repo_key(r, &policy_ns);
                    let mut source = m.source.clone();
                    if let Some(group) = source.group.as_mut() {
                        group.volume_group_snapshot_name = group_name(
                            base_name,
                            &group.namespace,
                            source.source_index as usize,
                            Some(&rkey),
                        );
                    }
                    MintCell {
                        name: fanout_child_name_for(
                            base_name,
                            &policy_ns,
                            Some((&target.namespace, &target.name)),
                            Some(r),
                        ),
                        source: Some(source),
                        repository: Some(normalized_repository_ref(r, &policy_ns)),
                    }
                })
            })
            .collect(),
    }
}

/// **Pure.** Expand one policy's sources against an already-matched PVC set.
///
/// `matched` is `(namespace, name)` per source index — the caller does the
/// cluster IO ([`match_pvcs`]), this decides the names and pins.
///
/// Returns `Ok(None)` when the policy has no selector source at all, meaning
/// "mint exactly one child with no `spec.source`", i.e. today's behavior. That
/// distinction matters: an empty `Vec` would mean "a selector matched nothing",
/// which is a different and much louder situation.
///
/// # The collision guard
///
/// `sourcePathStrategy` defaults to `PvcName` → `/pvc/<name>`. A selector with
/// a cross-namespace `namespaceSelector` matching a PVC called `data` in two
/// namespaces therefore yields **two kopia sources at the identical
/// `user@host:/pvc/data`**, silently merging two volumes' histories into one
/// stream — under a single `KOPIA_KEEP_MAX` retention pin, so they also prune
/// each other. `detect_identity_collision` cannot catch this: it compares
/// across policies and skips self. So it is caught here, before anything is
/// created.
pub fn expand_sources(
    policy: &SnapshotPolicy,
    base_name: &str,
    matched: &BTreeMap<usize, Vec<PvcTargetRef>>,
) -> Result<Option<Vec<ExpandedMember>>, ValidationError> {
    let policy_ns = policy.namespace().unwrap_or_default();
    if !policy.spec.sources.iter().any(|s| s.pvc_selector.is_some()) {
        return Ok(None);
    }
    let mut members: Vec<ExpandedMember> = Vec::new();
    // path -> (target, source index) that first produced it.
    let mut paths: BTreeMap<String, (PvcTargetRef, usize)> = BTreeMap::new();
    let grouped =
        policy.spec.group_by == Some(crate::snapshot_policy::GroupBy::VolumeGroupSnapshot);
    // How many members land in each namespace, computed up front: a
    // VolumeGroupSnapshot is namespaced and its `source.selector` is
    // namespace-local, so a selector spanning namespaces yields ONE GROUP PER
    // NAMESPACE — the consistency guarantee is per-namespace, not global.
    // Keyed by SOURCE too, not just namespace: one VolumeGroupSnapshot is built
    // from ONE source's label selector, so two selector sources in the same
    // namespace are two separate captures, and counting them together would
    // wrongly promote a pair of one-PVC sources into a "group".
    let mut per_group: BTreeMap<(&str, usize), usize> = BTreeMap::new();
    if grouped {
        for (index, source) in policy.spec.sources.iter().enumerate() {
            if source.pvc_selector.is_none() {
                continue;
            }
            for t in matched.get(&index).into_iter().flatten() {
                *per_group.entry((t.namespace.as_str(), index)).or_default() += 1;
            }
        }
    }

    for (index, source) in policy.spec.sources.iter().enumerate() {
        if source.pvc_selector.is_none() {
            continue;
        }
        let strategy = strategy_for(source);
        for target in matched.get(&index).into_iter().flatten() {
            // Collision check against every path this expansion has produced.
            let eff = EffectiveSource {
                index,
                pvc: Some(target.clone()),
                nfs_path: None,
                // A selector source is always PVC-shaped; a stream source never
                // expands (it is one artifact per Snapshot, and admission requires
                // it to be its policy's only source).
                stream: None,
                source_path_override: source.source_path_override.clone(),
                read_only: snapshot_policy::source_read_only(source),
            };
            let path = eff
                .kopia_source_path(strategy)
                .unwrap_or_else(|| "/data".to_string());
            // ANY repeated path is refused, not just one produced by two
            // DIFFERENT PVCs. Two selector sources that both match the same PVC
            // land on one path AND one child name, so the second would
            // force-server-side-apply over the first and one backup would
            // vanish with no error — the same silent-overwrite class as a
            // clipped slot stamp.
            if let Some((prev, prev_index)) = paths.insert(path.clone(), (target.clone(), index)) {
                let same_pvc = prev.namespace == target.namespace && prev.name == target.name;
                // The same PVC listed twice by the SAME source is a listing
                // artifact (`match_pvcs` already dedupes; this keeps
                // `expand_sources` idempotent for any caller). Skip it rather
                // than reporting a configuration error that isn't one.
                if same_pvc && prev_index == index {
                    continue;
                }
                let reason = if same_pvc {
                    format!(
                        "SnapshotPolicy `{}` has two `pvcSelector` sources that both match \
                         `{}/{}` (path `{path}`). Fix: narrow the selectors so each PVC matches \
                         only one source",
                        policy.name_any(),
                        target.namespace,
                        target.name,
                    )
                } else if let Some(i) = [index, prev_index].into_iter().find(|i| {
                    policy
                        .spec
                        .sources
                        .get(*i)
                        .and_then(|s| s.source_path_override.as_deref())
                        == Some(path.as_str())
                }) {
                    // A `sourcePathOverride` PRODUCED this path: it wins at
                    // `kopia_source_path`'s first branch, so the strategy is
                    // never consulted and "set sourcePathStrategy" would be a
                    // remedy that does nothing. Name the real cause instead.
                    format!(
                        "SnapshotPolicy `{}` pvcSelector matches both `{}/{}` and `{}/{}`, but \
                         `spec.sources[{i}].sourcePathOverride` gives them the same path \
                         `{path}`, so their backups would overwrite each other. Fix: remove \
                         that `sourcePathOverride` and use `sourcePathStrategy` (`PvcName` or \
                         `PvcNamespacedName`), or move the override onto its own `pvc:` \
                         source",
                        policy.name_any(),
                        prev.namespace,
                        prev.name,
                        target.namespace,
                        target.name,
                    )
                } else {
                    format!(
                        "SnapshotPolicy `{}` pvcSelector matches both `{}/{}` and `{}/{}`, \
                         which get the same path `{path}` under `sourcePathStrategy: PvcName`, \
                         so their backups would overwrite each other. Fix: set \
                         `sourcePathStrategy: PvcNamespacedName` on that source",
                        policy.name_any(),
                        prev.namespace,
                        prev.name,
                        target.namespace,
                        target.name,
                    )
                };
                return Err(ValidationError::InvalidFieldValue {
                    field: "spec.sources[].pvcSelector".to_string(),
                    reason,
                });
            }
            members.push(ExpandedMember {
                name: fanout_child_name(base_name, &policy_ns, &target.namespace, &target.name),
                source: SnapshotSourceRef {
                    source_index: index as u32,
                    target: SnapshotSourceTarget::Pvc(target.clone()),
                    // A one-member "group" buys nothing and costs a
                    // VolumeGroupSnapshotClass requirement (and a Beta API
                    // group many clusters do not serve), so it degrades to the
                    // ordinary per-PVC VolumeSnapshot path.
                    group: (grouped
                        && per_group
                            .get(&(target.namespace.as_str(), index))
                            .copied()
                            .unwrap_or(0)
                            > 1)
                    .then(|| SnapshotSourceGroup {
                        namespace: target.namespace.clone(),
                        // Repo dimension: none HERE — `expand_sources` emits
                        // repo-agnostic members, and `mint_cells` re-derives
                        // this name with `Some(repo_key)` per repository for a
                        // multi-repo policy. Passing None keeps single-repo
                        // names byte-identical to the legacy form.
                        volume_group_snapshot_name: group_name(
                            base_name,
                            &target.namespace,
                            index,
                            None,
                        ),
                    }),
                },
            });
        }
    }
    Ok(Some(members))
}
