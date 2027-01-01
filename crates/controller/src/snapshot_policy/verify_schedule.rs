//! Verification SCHEDULING for the live-policy pass: the per-member #168
//! success gate, each cell's last-verified anchor, and the verify loop over the
//! READY (repository x member) grid (thin orchestration over
//! [`crate::verification::verify_step`]).

use chrono::{DateTime, Utc};
use kube::ResourceExt;

use kopiur_api::{Snapshot, SnapshotPolicy};

use super::identity::recorded_lookup_for_path;
use super::readiness::PolicyRepoTarget;
use super::retention_view;
use super::verify_fold::MultiVerification;
use super::verify_queue::VerifyQueueState;
use crate::context::Context;
use crate::error::Result;

/// **Pure.** Whether THIS repository holds a verifiable snapshot from this
/// policy — the per-repo #168 verification-gate input for the multi-repo
/// shape: a retention-visible (`Succeeded` + provenance) row whose mint-time
/// pin names the repository. Unpinned successes (pre-fan-out history) count
/// for NO repo — their repository is not knowable from the spec, and unlocking
/// a repo with no snapshot would only mint a mover Job that fails "no snapshot
/// to verify"; the spec-pin backfill converges old rows onto pins quickly, and
/// the discovered-row probe covers adopted repositories meanwhile.
pub(super) fn multi_repo_has_success(backups: &[Snapshot], repo_key: &str) -> bool {
    backups.iter().any(|b| {
        retention_view(b).is_some()
            && b.spec.repository.as_ref().is_some_and(|pin| {
                let ns = b.namespace().unwrap_or_default();
                kopiur_api::common::repo_key(pin, &ns) == repo_key
            })
    })
}

/// **Pure.** The kopia source path a child `Snapshot` actually backed up,
/// derived exactly the way the backup side derived it
/// ([`kopiur_api::expand::effective_source`] + `strategy_for`). `None` when it
/// cannot be derived — a child minted against an older recipe shape, which must
/// never be mistaken for a match.
pub(super) fn child_kopia_source_path(policy: &SnapshotPolicy, child: &Snapshot) -> Option<String> {
    let eff = kopiur_api::expand::effective_source(policy, child.spec.source.as_ref()).ok()?;
    let strategy = kopiur_api::expand::strategy_for(policy.spec.sources.get(eff.index)?);
    eff.kopia_source_path(strategy)
}

/// **Pure.** Whether a SUCCEEDED child of this policy already covers
/// `member_path` — the PER-MEMBER #168 verification gate (#456).
///
/// Per member, not per policy: a PVC that joins the selector LATER has no
/// snapshot of its own, and unlocking it because a SIBLING succeeded reopens
/// exactly the #456 false pass — its quick verify would filter on a path with
/// no manifests, match zero and exit 0.
///
/// `repo_key` narrows to one repository for a multi-repo policy (a child counts
/// only for the repository its `spec.repository` pin names, same rule as
/// [`multi_repo_has_success`]).
pub(super) fn member_has_success(
    policy: &SnapshotPolicy,
    backups: &[Snapshot],
    repo_key: Option<&str>,
    member_path: &str,
) -> bool {
    backups.iter().any(|b| {
        if retention_view(b).is_none() {
            return false;
        }
        if let Some(key) = repo_key {
            let ns = b.namespace().unwrap_or_default();
            let pinned_here = b
                .spec
                .repository
                .as_ref()
                .is_some_and(|pin| kopiur_api::common::repo_key(pin, &ns) == key);
            if !pinned_here {
                return false;
            }
        }
        child_kopia_source_path(policy, b).as_deref() == Some(member_path)
    })
}

/// **Pure.** One (repository x member) verify cell's last-verified anchor.
///
/// * a fan-out member anchors on ITS OWN stamp, so member B's recent verify
///   never defers member A's due slot (the same per-repository reasoning #368
///   applied one dimension up);
/// * a multi-repo, single-member cell anchors on its folded per-repo entry;
/// * the classic single-repo single-member cell anchors on the flat
///   `status.lastVerified` — byte-identical behavior.
pub(super) fn verify_cell_anchor(
    config: &SnapshotPolicy,
    folded: Option<&MultiVerification>,
    stamps: &std::collections::BTreeMap<String, String>,
    stamp_key: Option<&str>,
    is_fanout: bool,
    repo_key: Option<&str>,
    namespace: &str,
) -> Option<DateTime<Utc>> {
    let parse_ts = kopiur_api::common::parse_rfc3339_utc;
    if is_fanout {
        return stamp_key
            .and_then(|k| stamps.get(k))
            .map(String::as_str)
            .and_then(parse_ts);
    }
    match (folded, repo_key) {
        (Some(mv), Some(key)) => mv
            .folded
            .entries
            .iter()
            .find(|e| kopiur_api::common::repo_key(&e.repository, namespace) == key)
            .and_then(|e| e.last_verified.as_deref())
            .and_then(parse_ts),
        _ => config
            .status
            .as_ref()
            .and_then(|s| s.last_verified.as_deref())
            .and_then(parse_ts),
    }
}

/// The verification scheduling loop over the (READY repository x member) grid
/// (thin orchestration over [`crate::verification::verify_step`]).
///
/// The classic shape — a single repository and a single member — runs exactly
/// one step with the flat `lastVerified` anchor (byte-identical behavior). A
/// multi-repo policy adds a repository dimension (#368) and a `pvcSelector`
/// policy adds a member dimension (#456); both together are the full grid.
///
/// Two hoists, both because this function runs ONCE per reconcile while
/// `verify_step` runs once per cell: `match_pvcs` (the caller's
/// `verify_members`) and the #168 discovered-snapshot probe (per repository —
/// it is a per-repository fact).
///
/// Concurrency: quick members of one repository run CONCURRENTLY (independent
/// short reads), while deep members run SEQUENTIALLY (`deep_hold`) — each deep
/// member provisions its own `deep.capacity` of scratch, so a 4-PVC policy at
/// `500Gi` would otherwise ask for 2 TiB of ephemeral storage at once.
///
/// Returns the minimum requested requeue and, when a due verify is waiting
/// behind a repository's verify cap (#892), where.
pub(super) struct VerifySteps<'a> {
    /// The READY repository targets, in spec order.
    pub(super) ready: &'a [&'a PolicyRepoTarget],
    /// The entry-keyed fold, `None` for the classic flat shape.
    pub(super) folded: Option<&'a MultiVerification>,
    /// The verification members (#456) — one per matched PVC for a selector
    /// policy, exactly one otherwise, EMPTY when a selector matched nothing.
    pub(super) members: &'a [crate::verification::VerifyMember],
    /// This policy's child Snapshots (the #168 gate's per-repository input).
    pub(super) backups: &'a [Snapshot],
    /// Whether this policy has any successful backup (the single-repo #168 input).
    pub(super) has_successful_snapshot: bool,
}

/// The per-repository inputs [`verify_verify_cells`] needs, grouped so its
/// signature stays readable.
pub(super) struct VerifyCellInputs<'a> {
    /// This policy's child Snapshots (the per-member success input).
    pub(super) backups: &'a [Snapshot],
    /// `Some(normalized repo key)` for a multi-repository policy.
    pub(super) repo_key: Option<&'a str>,
    /// Whether this repository holds ANY successful backup from the policy —
    /// the input a path-less (non-selector) member keeps using.
    pub(super) repo_has_successful: bool,
}

/// One `(has_successful, identity key)` pair per verification member, under ONE
/// repository. Fallible: the identity resolves through
/// [`recorded_lookup_for_path`], so an unresolvable CEL expression parks the
/// policy here rather than silently gating it forever (a gated cell never
/// reaches the work-spec build that would otherwise surface it).
///
/// **The `source_path` argument is load-bearing.** It must be the MEMBER's own
/// derived path, not `None`: the identity key is compared against what the
/// catalog recorded for a discovered/replicated row, and the catalog records
/// the per-member path. Passing `None` here would resolve a different address
/// for every selector member, the #168 escape hatch would never match, and it
/// would be silently dead forever (fail-closed, so nothing would notice).
/// Guarded by `verification::tests::the_member_path_is_what_makes_the_discovered_unlock_match`.
pub(super) fn verify_verify_cells(
    config: &SnapshotPolicy,
    namespace: &str,
    target: &PolicyRepoTarget,
    verify_members: &[crate::verification::VerifyMember],
    inputs: VerifyCellInputs<'_>,
) -> Result<Vec<(bool, crate::verification::IdentityKey)>> {
    verify_members
        .iter()
        .map(|m| {
            let has_successful = match m.source_path.as_deref() {
                Some(path) => member_has_success(config, inputs.backups, inputs.repo_key, path),
                None => inputs.repo_has_successful,
            };
            let lookup = recorded_lookup_for_path(
                config,
                namespace,
                &target.repo,
                m.source_path.as_deref(),
            )?;
            Ok((has_successful, crate::verification::lookup_key(&lookup)))
        })
        .collect()
}

/// [`run_verify_steps`]' answer.
#[derive(Debug, Default)]
pub(super) struct VerifyStepsOutcome {
    /// The minimum requeue any cell asked for.
    pub(super) requeue: Option<std::time::Duration>,
    /// Whether any cell waits behind its repository's verify cap (#892),
    /// folded over the cells that were evaluated.
    pub(super) queue: VerifyQueueState,
    /// The first error a repository or a cell failed with. The grid does NOT
    /// stop at it: the remaining cells still run and [`Self::queue`] still
    /// describes them, so one failing cell neither starves its siblings nor
    /// leaves a stale `VerificationQueued=True` behind. The caller records the
    /// queue state, then returns this.
    pub(super) error: Option<crate::error::Error>,
}

impl VerifyStepsOutcome {
    /// Keep the first error; log the later ones (only one can be returned).
    fn failed(&mut self, policy: &str, err: crate::error::Error) {
        match self.error {
            None => self.error = Some(err),
            Some(_) => tracing::warn!(
                %policy,
                error = %err,
                "another verification cell failed in the same pass"
            ),
        }
    }

    /// Fold one evaluated cell in. Returns its `deep_active`.
    fn observe(
        &mut self,
        out: crate::verification::VerifyStepResult,
        rref: &kopiur_api::common::RepositoryRef,
    ) -> bool {
        self.queue = std::mem::take(&mut self.queue).observe(out.outcome, rref);
        if let Some(rq) = out.requeue {
            self.requeue = Some(self.requeue.map_or(rq, |c| c.min(rq)));
        }
        out.deep_active
    }
}

/// See [`VerifySteps`]. Infallible by design: every failure is carried in
/// [`VerifyStepsOutcome::error`] beside the state of the cells that did run.
pub(super) async fn run_verify_steps(
    config: &SnapshotPolicy,
    ctx: &Context,
    namespace: &str,
    steps: &VerifySteps<'_>,
) -> VerifyStepsOutcome {
    let mut outcome = VerifyStepsOutcome::default();
    if config.spec.verification.is_none() {
        return outcome;
    }
    // A `pvcSelector` that matched nothing: spawn nothing, stamp nothing (the
    // caller warned). Mirrors `SlotMintPlan::NothingMatched` on the backup side
    // — emphatically NOT a pathless run, which is what #456 was.
    if steps.members.is_empty() {
        return outcome;
    }
    let is_multi = kopiur_api::is_multi_repo(&config.spec);
    let stamps = config
        .status
        .as_ref()
        .map(|s| s.verification_stamps.clone())
        .unwrap_or_default();
    let policy = config.name_any();
    let mut deep_hold = false;
    for t in steps.ready {
        let repo_key = is_multi.then(|| kopiur_api::common::repo_key(&t.rref, namespace));
        let grid = RepoGrid {
            config,
            ctx,
            namespace,
            steps,
            stamps: &stamps,
            target: t,
            repo_key,
        };
        if let Err(err) = grid.run(&mut outcome, &mut deep_hold).await {
            outcome.failed(&policy, err);
        }
    }
    outcome
}

/// One READY repository's column of the verify grid.
struct RepoGrid<'a> {
    config: &'a SnapshotPolicy,
    ctx: &'a Context,
    namespace: &'a str,
    steps: &'a VerifySteps<'a>,
    stamps: &'a std::collections::BTreeMap<String, String>,
    target: &'a PolicyRepoTarget,
    /// `Some(normalized repo key)` for a multi-repository policy.
    repo_key: Option<String>,
}

impl RepoGrid<'_> {
    /// Step every member cell of this repository. `Err` only for a failure
    /// of the repository's shared inputs (its cells cannot be evaluated at
    /// all); a single cell's failure is folded into `outcome` and the next
    /// cell still runs.
    async fn run(&self, outcome: &mut VerifyStepsOutcome, deep_hold: &mut bool) -> Result<()> {
        let Self {
            config,
            ctx,
            namespace,
            steps,
            stamps,
            target: t,
            repo_key,
        } = self;
        let repo_has_successful = match repo_key.as_deref() {
            Some(key) => multi_repo_has_success(steps.backups, key),
            None => steps.has_successful_snapshot,
        };
        // #456: the #168 gate is per (repository x member). A member has a
        // verifiable snapshot when a Succeeded child of this policy covers ITS
        // path, or when the repository holds a discovered/replicated row AT ITS
        // IDENTITY. A path-less (non-selector) member keeps the per-policy /
        // per-repository success input, byte-identically.
        let cells = verify_verify_cells(
            config,
            namespace,
            t,
            steps.members,
            VerifyCellInputs {
                backups: steps.backups,
                repo_key: repo_key.as_deref(),
                repo_has_successful,
            },
        )?;
        // The identities of this repository's adopted/replicated rows, read ONCE
        // per repository and only for the identities still GATED. Narrowed by
        // identity rather than a bare "this repository holds SOME foreign row":
        // that unlocked a brand-new policy on a SHARED repository (the ordinary
        // shape there) for an identity with no manifest, which, now that a
        // quick verify covering nothing is terminal, meant a FAILED verify Job
        // every slot until its first own backup.
        let discovered = crate::verification::discovered_identity_index(
            ctx,
            &t.repo,
            &crate::verification::probe_identities(&cells),
        )
        .await?;
        for (member, (has_successful, identity)) in steps.members.iter().zip(cells.iter()) {
            let has_discovered = discovered.contains(identity);
            let key =
                crate::verification::stamp_key(repo_key.as_deref(), member.member_tag.as_deref());
            let vt = crate::verification::VerifyTarget {
                rref: &t.rref,
                repo: &t.repo,
                repo_key: repo_key.clone(),
                last_verified: verify_cell_anchor(
                    config,
                    steps.folded,
                    stamps,
                    key.as_deref(),
                    member.member_tag.is_some(),
                    repo_key.as_deref(),
                    namespace,
                ),
                has_successful: *has_successful,
                source_path: member.source_path.as_deref(),
                member_tag: member.member_tag.as_deref(),
            };
            let step = crate::verification::verify_step(
                config,
                ctx,
                &vt,
                namespace,
                has_discovered,
                *deep_hold,
            )
            .await;
            match step {
                Ok(out) => *deep_hold |= outcome.observe(out, &t.repo.repository_ref()),
                Err(err) => outcome.failed(&config.name_any(), err),
            }
        }
        Ok(())
    }
}

/// The verification member grid (#456), out of the pass's ONE member
/// resolution (`run_outcome::resolve_cell_members` — one `match_pvcs` LIST per
/// RECONCILE, never per repository, shared with the #871 run-outcome cells).
/// Empty unless the policy actually configures verification. A `pvcSelector`
/// policy fans out to one cell per matched PVC, each verifying its OWN kopia
/// source path; every other shape yields exactly one member with no member
/// dimension.
pub(super) fn verify_members_logged(
    config: &SnapshotPolicy,
    name: &str,
    members: Option<&[crate::verification::VerifyMember]>,
) -> Vec<crate::verification::VerifyMember> {
    let verify_members = match config.spec.verification.is_some() {
        true => members.map(<[_]>::to_vec).unwrap_or_default(),
        false => Vec::new(),
    };
    if config.spec.verification.is_some() && verify_members.is_empty() {
        tracing::warn!(
            policy = %name,
            "verification is set but the pvcSelector matched no PersistentVolumeClaim, so \
             nothing is verified. Fix: check the selector's labels."
        );
    }
    verify_members
}
