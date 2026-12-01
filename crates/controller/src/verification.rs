//! First-class backup verification scheduling (ADR-0005 §4).
//!
//! Mirrors the `Maintenance` scheduling kernel (`crate::maintenance`): the
//! `SnapshotPolicy` reconciler is the *scheduler*. Each reconcile it decides whether
//! a quick (`kopia snapshot verify`) or deep (scratch-restore) verification is due
//! — using croner + deterministic jitter via [`crate::snapshot_schedule::next_fire`],
//! seeded by the policy UID — then spawns at most one per-slot owned mover Job and
//! tracks it to terminal. The mover evaluates the optional CEL `successExpr` and
//! PATCHes `SnapshotPolicy.status.lastVerified`.
//!
//! Hardening matches maintenance: per-slot deterministic Job names (idempotency),
//! single-flight via a label selector, a repository-ready gate (the caller already
//! gates the policy on its Repository being Ready), and `ttlSecondsAfterFinished` so
//! finished Jobs self-reap.
//!
//! The scheduling decisions ([`due_tier`], [`next_verify_wakeup`]) are **pure** and
//! unit-tested; the Job spawn is thin IO.

use std::collections::{BTreeMap, BTreeSet};
use std::time::Duration;

use chrono::{DateTime, Utc};
use k8s_openapi::api::batch::v1::Job;
use kube::api::ListParams;
use kube::{Api, ResourceExt};

use kopiur_api::common::{CronSpec, ScheduleDefaults, ScratchDefaults};
use kopiur_api::{Origin, Snapshot, SnapshotPolicy, Verification};
use kopiur_mover::workspec::{
    DeepVerify, MoverOptions, MoverWorkSpec, Operation, QuickVerify, ResolvedIdentity, TargetRef,
    VerifyOp, VerifyTier,
};

use crate::consts::{
    API_VERSION, COMPONENT_LABEL, ORIGIN_LABEL, REPOSITORY_UID_LABEL, VERIFY_COMPONENT,
    VERIFY_INSTANCE_LABEL, VERIFY_MEMBER_LABEL, VERIFY_REPO_LABEL, VERIFY_SLOT_ANNOTATION,
};
use crate::context::Context;
use crate::error::{Error, Result};
use crate::io::{self, ResolvedRepository};
use crate::jobs::{
    self, CacheVolume, DEEP_SCRATCH_PATH, JobLimits, MoverJobInputs, VolumeMountSpec,
};
use crate::naming::short_hash;
use crate::snapshot::{backend_to_repository_connect, job_terminal_state};
use crate::snapshot_schedule::{next_fire, parse_go_duration};

/// How long a finished verify Job lingers before TTL-reaping.
const VERIFY_JOB_TTL_SECS: i64 = 3600;
/// Requeue while a verify Job is in flight.
const REQUEUE_RUNNING: Duration = Duration::from_secs(30);
/// Requeue after a failed verify Job (re-check / bounded retry once TTL-reaped).
const REQUEUE_FAILED: Duration = Duration::from_secs(300);
/// Requeue while verification is gated (no verifiable snapshot yet, #168). The
/// steady policy cadence — deliberately NOT [`REQUEUE_RUNNING`]'s 30s hot loop,
/// which [`next_verify_wakeup`] would otherwise produce for the past-due catch-up
/// slot. The first successful backup re-reconciles the policy promptly via its
/// child-Snapshot watch, so this never delays the first real verify.
const REQUEUE_GATED: Duration = Duration::from_secs(300);
/// Upper bound on any requeue so the schedule is re-evaluated within the heartbeat.
const REQUEUE_CAP: Duration = Duration::from_secs(1800);

/// Which verification tier to run, mirroring `MaintenanceMode`. Deep subsumes quick
/// (a deep restore-test is the stronger proof), so when both are due, deep wins.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum VerifyTierKind {
    /// Blob-level `kopia snapshot verify`.
    Quick,
    /// Scratch-restore restorability test.
    Deep,
}

impl VerifyTierKind {
    /// Stable one-char tag for the per-slot Job name.
    fn tag(self) -> &'static str {
        match self {
            VerifyTierKind::Quick => "q",
            VerifyTierKind::Deep => "d",
        }
    }
}

/// The instant after which to search for `tier`'s next slot: its last run (from
/// `status.lastVerified` for the freshest known verify) or a year ago so the first
/// reconcile fires. Both tiers share `lastVerified` (a single surfaced timestamp),
/// which is conservative: a just-run quick verify briefly defers a due deep one,
/// re-evaluated on the next reconcile.
fn tier_after(last_verified: Option<DateTime<Utc>>) -> DateTime<Utc> {
    last_verified.unwrap_or_else(|| Utc::now() - chrono::Duration::days(365))
}

/// The next cron slot for a verification `CronSpec` strictly after `after`, seeded by
/// the policy UID for a stable per-replica spread and evaluated in the cron's own
/// `timezone` (absent ⇒ the repository's `scheduleDefaults.timezone`, else UTC),
/// spread by the cron's own `jitter` (absent ⇒ the repository's
/// `scheduleDefaults.jitter`, else no jitter). Both tiers (quick and deep) run
/// through here, so both inherit.
fn slot_for(
    seed: &str,
    spec: &CronSpec,
    after: DateTime<Utc>,
    repo_defaults: Option<&ScheduleDefaults>,
) -> Result<DateTime<Utc>> {
    let jitter = kopiur_api::common::effective_jitter(
        spec.jitter.as_deref(),
        repo_defaults.and_then(|d| d.jitter.as_deref()),
    )
    .as_deref()
    .and_then(parse_go_duration);
    let tz = kopiur_api::common::resolve_tz_with_default(
        spec.timezone.as_deref(),
        repo_defaults.and_then(|d| d.timezone.as_deref()),
    );
    next_fire(&spec.cron, jitter, seed, after, tz)
}

/// Whether verification is *unlocked*: a snapshot actually exists to verify. Pure.
///
/// The `tier_after` catch-up (a "never verified" policy anchors a year ago so the
/// first slot is immediately past-due) is deliberate for missed slots — but on a
/// brand-new policy it would fire a verify Job *before any backup exists*, and the
/// mover fails hard (`deep verify found no snapshot to restore …`, #168). Gate it:
/// schedule no verify until either this policy has produced a successful backup
/// covering THIS member's path (`snapshot_policy::member_has_success`)
/// OR its resolved repository already contains a **discovered** (adopted) or
/// **replicated** row AT THIS MEMBER'S IDENTITY
/// (`discovered_identities`) — the adopted-repo escape hatch, where deep
/// verify legitimately resolves the latest repo snapshot for the identity.
///
/// Both inputs are per (repository x member). An earlier shape ORed in "this
/// repository holds SOME discovered/replicated row", which is the ordinary state
/// of a new policy on a shared repository (see
/// `AdoptionSummary::last_scan_unmatched`): it unlocked verification for an
/// identity with no manifest at all, and since a quick verify that covered
/// nothing is now terminal, that meant a FAILED verify Job every slot until the
/// policy's first own backup landed.
pub fn verification_unlocked(has_successful: bool, has_discovered: bool) -> bool {
    has_successful || has_discovered
}

/// Where to look for a repository's **discovered** (adopted) `Snapshot` CRs when
/// probing the #168 escape hatch. Derived purely from whether the policy's resolved
/// repository is namespaced or cluster-scoped — the two placements the catalog uses.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DiscoveredProbeScope {
    /// Namespaced [`Repository`](kopiur_api::Repository): the catalog materializes
    /// discovered rows in a single namespace ([`crate::catalog::Placement::Namespace`]),
    /// so a namespaced LIST there suffices.
    Namespace(String),
    /// Cluster-scoped [`ClusterRepository`](kopiur_api::ClusterRepository): the catalog
    /// scatters discovered rows across identity-hostname namespaces / the
    /// `fallbackNamespace` ([`crate::catalog::Placement::Cluster`]) — generally NOT the
    /// policy's namespace — so probe cluster-wide. The `repository-uid` label already
    /// scopes the LIST to this repository's rows, so the wide scan can't false-positive
    /// on another repo's discovered snapshots.
    ClusterWide,
}

/// **Pure.** Decide where [`discovered_identities`] should LIST, from the
/// resolved repository's own namespace ([`ResolvedRepository::repo_namespace`]).
///
/// Namespaced repos probe **their own** namespace, not the probing policy's: the
/// catalog materializes discovered rows in the repository's namespace
/// ([`crate::catalog::Placement::Namespace`]), and `RepositoryRef` allows a policy to
/// reference a `Repository` in a different namespace from its own
/// (`kopiur_api::validate::repository`) — so a same-namespace assumption silently
/// never unlocks verification for a cross-namespace-referenced adopted repository. A
/// `ClusterRepository` (`repo_namespace: None`) scatters its rows across arbitrary,
/// per-identity namespaces the reconciler can't enumerate a priori, so the only
/// correct probe there is cluster-wide — otherwise an *adopted* `ClusterRepository`
/// would never unlock verification before its first child backup (#168 regression).
pub fn discovered_probe_scope(repo_namespace: Option<&str>) -> DiscoveredProbeScope {
    match repo_namespace {
        Some(ns) => DiscoveredProbeScope::Namespace(ns.to_string()),
        None => DiscoveredProbeScope::ClusterWide,
    }
}

// --- #456: the (repository x member) verify grid -----------------------------

/// How many hex chars of [`crate::naming::wide_hash`] the member tag keeps —
/// **12, i.e. 48 bits**, and the width is a calculation, not a convention.
///
/// This tag names the verify Job (`-m<tag>`), rides
/// [`VERIFY_MEMBER_LABEL`], and keys `status.verificationStamps`, so two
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
/// keeps [`verify_job_name`] within 52 and its `rsplit_once("-vfy-")` parse
/// total. See that function.
const MEMBER_TAG_HEX: usize = 12;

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
    /// ([`job_blocks_cell`]).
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
fn tag_members<F>(paths: Vec<String>, tag: F) -> Result<Vec<VerifyMember>>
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

/// How many `Snapshot` rows one page of the #168 discovered-identity probe
/// reads. Only the identity triples are retained, so this bounds the request
/// size, not the result.
const DISCOVERED_PROBE_PAGE_SIZE: u32 = 500;

/// A kopia identity reduced to its comparable triple —
/// `(username, hostname, sourcePath)` — for the #168 discovered-row probe.
///
/// Same equality rule as adoption's own structural match: all three components
/// must be equal, and `None` is deliberately DISTINCT from `Some("")` (a
/// pathless identity is a different kopia address from one with an empty path).
pub type IdentityKey = (String, String, Option<String>);

/// **Pure.** See [`IdentityKey`].
pub fn identity_key(id: &kopiur_api::common::ResolvedIdentity) -> IdentityKey {
    (
        id.username.clone(),
        id.hostname.clone(),
        id.source_path.clone(),
    )
}

/// **Pure.** Which identities the #168 catalog probe is worth asking about:
/// the still-GATED members' only, given `(has_successful, identity key)` per
/// member.
///
/// An EMPTY result means skip the read entirely — once every member has a
/// Succeeded child covering its own path, no adopted row can change any
/// outcome, so the paged LIST is not worth a request. Handing the wanted set to
/// [`discovered_identities`] also lets it drop every irrelevant row and stop as
/// soon as all of them are found, which collapses the common case to one page.
pub fn probe_identities(cells: &[(bool, IdentityKey)]) -> BTreeSet<IdentityKey> {
    cells
        .iter()
        .filter(|(has_successful, _)| !has_successful)
        .map(|(_, key)| key.clone())
        .collect()
}

/// **Pure.** The `status.verificationStamps` key one (repository, member) cell
/// stamps, or `None` for the classic flat `status.lastVerified` write.
///
/// `#` is the member separator because it cannot occur in a repo key
/// ([`kopiur_api::common::repo_key`] is `Kind/ns/name`), which makes
/// [`parse_stamp_key`] total and unambiguous. A member-only key (a single-repo
/// policy that fans out) is therefore `#<member_tag>` — an empty repo segment.
pub fn stamp_key(repo_key: Option<&str>, member_tag: Option<&str>) -> Option<String> {
    // The load-bearing invariant of the whole prune. If a repo key ever
    // admitted '#', `parse_stamp_key` would split it in the wrong place, the
    // repo segment would not match any current key, and `stamp_key_live` would
    // delete a LIVE stamp every reconcile — `lastVerified` would silently never
    // advance and a due deep verify would re-fire forever. Asserted over real
    // `repo_key` output in `tests::repo_keys_are_hash_free_so_the_separator_is_unambiguous`.
    debug_assert!(
        repo_key.is_none_or(|r| !r.contains('#')),
        "repository key {repo_key:?} contains the '#' member separator"
    );
    match (repo_key, member_tag) {
        (None, None) => None,
        (Some(r), None) => Some(r.to_string()),
        (r, Some(m)) => Some(format!("{}#{m}", r.unwrap_or(""))),
    }
}

/// **Pure and total.** Split a persisted stamp key into its
/// `(repository segment, member tag)`. A key with no `#` is repo-only (the
/// #368 shape); an empty repository segment is a single-repo fan-out.
pub fn parse_stamp_key(key: &str) -> (&str, Option<&str>) {
    match key.rsplit_once('#') {
        Some((repo, member)) => (repo, Some(member)),
        None => (key, None),
    }
}

/// **Pure.** Whether a persisted `verificationStamps` key still describes a
/// LIVE cell, i.e. must survive the prune.
///
/// `repo_keys` carries the empty string for a single-repo policy (the
/// repo-agnostic segment its keys use). `member_tags` is empty when the policy
/// does not fan out.
///
/// This replaces the #368 prune, which kept a key only when it equalled a
/// current repo key **exactly** — so it deleted every member-keyed stamp on the
/// very next reconcile (and, for a single-repo policy, nulled the whole map
/// every pass). With the stamps gone the fold could never advance
/// `lastVerified`, and a due deep verify re-fired every slot forever.
pub fn stamp_key_live(key: &str, repo_keys: &BTreeSet<&str>, member_tags: &BTreeSet<&str>) -> bool {
    let (repo, member) = parse_stamp_key(key);
    repo_keys.contains(repo)
        && match member {
            Some(m) => member_tags.contains(m),
            // A bare repo key is live only while there is no member dimension:
            // once the policy fans out, the pre-fan-out stamp described a
            // PATHLESS run that false-passed and must not anchor anything.
            None => member_tags.is_empty(),
        }
}

/// Decide which verification tier is due now, preferring deep (it subsumes quick).
/// Returns the tier + its scheduled slot, or `None` if nothing is due. Pure given
/// the policy's `verification`, the seed, the last-verified time, `now`, the
/// repository's `scheduleDefaults` (`repo_defaults`, GitHub #174 item 3), and
/// whether verification is `unlocked` ([`verification_unlocked`]) — a locked policy
/// is never due (the #168 gate), so the catch-up slot is not consumed until a
/// snapshot exists.
pub fn due_tier(
    verification: &Verification,
    seed: &str,
    last_verified: Option<DateTime<Utc>>,
    now: DateTime<Utc>,
    repo_defaults: Option<&ScheduleDefaults>,
    unlocked: bool,
) -> Option<(VerifyTierKind, DateTime<Utc>)> {
    if !unlocked {
        return None;
    }
    let after = tier_after(last_verified);
    if let Some(d) = &verification.deep
        && let Ok(slot) = slot_for(seed, &d.schedule, after, repo_defaults)
        && now >= slot
    {
        return Some((VerifyTierKind::Deep, slot));
    }
    // `quick.schedule == None` ⇒ quick tier disabled. This is the old-shape
    // decode-tolerance path: a stale persisted `quick: {cron: ...}` decodes as
    // `schedule: None`, so the quick tier is simply not due (never panics/wedges);
    // new writes with the old shape are rejected at admission.
    if let Some(q) = &verification.quick
        && let Some(schedule) = &q.schedule
        && let Ok(slot) = slot_for(seed, schedule, after, repo_defaults)
        && now >= slot
    {
        return Some((VerifyTierKind::Quick, slot));
    }
    None
}

/// How long until the next verification slot (either tier), measured from
/// `last_verified`. Floored at the running cadence, capped by `REQUEUE_CAP`.
pub fn next_verify_wakeup(
    verification: &Verification,
    seed: &str,
    last_verified: Option<DateTime<Utc>>,
    now: DateTime<Utc>,
    repo_defaults: Option<&ScheduleDefaults>,
) -> Duration {
    let after = tier_after(last_verified);
    let mut earliest: Option<DateTime<Utc>> = None;
    for spec in [
        verification
            .quick
            .as_ref()
            .and_then(|q| q.schedule.as_ref()),
        verification.deep.as_ref().map(|d| &d.schedule),
    ]
    .into_iter()
    .flatten()
    {
        if let Ok(slot) = slot_for(seed, spec, after, repo_defaults) {
            earliest = Some(earliest.map_or(slot, |e| e.min(slot)));
        }
    }
    match earliest {
        // A future slot: sleep until it (floored/capped).
        Some(slot) if slot > now => (slot - now)
            .to_std()
            .unwrap_or(REQUEUE_CAP)
            .min(REQUEUE_CAP)
            .max(REQUEUE_RUNNING),
        // A past-due slot: the prompt 30s cadence, since the caller then spawns and
        // tracks the Job.
        Some(_) => REQUEUE_RUNNING,
        // No live schedule at all (e.g. an old-shape quick-only policy whose
        // `quick.schedule` decoded to `None`, with no deep): nothing will ever come
        // due, so floor at the steady cadence rather than the 30s hot loop.
        None => REQUEUE_GATED,
    }
}

/// The requeue delay when no verify tier is due, honoring the #168 gate. A gated
/// policy (`!unlocked`) requeues at the steady cadence ([`REQUEUE_GATED`]) — never
/// [`next_verify_wakeup`]'s past-due 30s hot loop — since it is re-triggered by its
/// first successful child Snapshot. An unlocked policy sleeps until its next slot
/// (capped by [`REQUEUE_CAP`]). Pure so the gated-vs-scheduled requeue is testable.
fn idle_requeue(
    verification: &Verification,
    seed: &str,
    last_verified: Option<DateTime<Utc>>,
    now: DateTime<Utc>,
    repo_defaults: Option<&ScheduleDefaults>,
    unlocked: bool,
) -> Duration {
    if unlocked {
        next_verify_wakeup(verification, seed, last_verified, now, repo_defaults).min(REQUEUE_CAP)
    } else {
        REQUEUE_GATED
    }
}

/// Deterministic, ≤52-char, DNS-1123-safe per-slot verify Job name:
/// `<policy>-vfy-<q|d>-<unix_slot>` (truncate+hash long policy names, like
/// maintenance).
///
/// `repo6` is the 6-hex per-repository tag ([`crate::naming::repo_tag6`]),
/// present ONLY for a multi-repository policy: `<policy>-vfy-<q|d>-<r6>-<unix>`.
/// `member_tag` is the 12-hex per-member tag ([`member_tag`]), present for every
/// member of a `pvcSelector` policy (#456) — a one-match selector included:
/// `<policy>-vfy-<q|d>[-<r6>]-m<m6>-<unix>`. Both are spliced BETWEEN the tier
/// and the unix slot, so the single-repo non-selector shape (both `None`) stays
/// byte-identical to every prior operator and an in-flight slot's Job is still
/// found by name across an upgrade (slot continuity — a renamed slot would
/// double-spawn).
///
/// `MAX` is **52, not 63**: the remaining 11 bytes of the 63-byte label budget
/// are reserved for the `-<5-char>` pod-name suffix Kubernetes appends.
///
/// Worst case (both tags present) the suffix is 38 bytes —
/// `-vfy-` + tier + `-<6 hex>` + `-m<12 hex>` + `-` + a 10-digit unix slot — so
/// the policy-name budget is 14 and a truncated name keeps 5 chars plus its
/// 8-hex [`short_hash`]. That is still total and still unambiguous: the hash is
/// over the FULL policy name, the suffix is appended WHOLE (so truncation can
/// never merge two members or two tiers), the tail after `-vfy-` is hex and
/// digits only — `vfy` is not hex — so [`job_tier`]'s `rsplit_once("-vfy-")`
/// always splits on the separator this function wrote, and `keep >= 1` means
/// the name can never begin with `-`.
fn verify_job_name(
    policy: &str,
    tier: VerifyTierKind,
    slot: DateTime<Utc>,
    repo6: Option<&str>,
    member_tag: Option<&str>,
) -> String {
    const MAX: usize = 52;
    let repo_seg = repo6.map(|r6| format!("-{r6}")).unwrap_or_default();
    let member_seg = member_tag.map(|m6| format!("-m{m6}")).unwrap_or_default();
    let suffix = format!(
        "-vfy-{}{repo_seg}{member_seg}-{}",
        tier.tag(),
        slot.timestamp()
    );
    let budget = MAX.saturating_sub(suffix.len());
    if policy.len() <= budget {
        format!("{policy}{suffix}")
    } else {
        let hash = short_hash(policy);
        let keep = budget.saturating_sub(hash.len() + 1);
        let trunc: String = policy.chars().take(keep).collect();
        format!("{trunc}-{hash}{suffix}")
    }
}

/// One repository's verify-scheduling inputs, prepared by the `SnapshotPolicy`
/// reconciler per target. The single-repo shape passes exactly one with
/// `repo_key: None` (byte-identical behavior — flat `status.lastVerified`
/// anchor, un-suffixed Job names, mover stamps the flat field); a multi-repo
/// policy passes one per READY repository with `repo_key: Some(_)`.
pub struct VerifyTarget<'a> {
    /// The spec's ref for this repository, as written (creds naming + resolution).
    pub rref: &'a kopiur_api::common::RepositoryRef,
    /// The resolved repository surface.
    pub repo: &'a ResolvedRepository,
    /// `Some(normalized repo key)` for a multi-repo policy — flows into the
    /// Job name's `<r6>` segment, the [`VERIFY_REPO_LABEL`] single-flight
    /// scope, and the work spec (so the mover stamps the entry-keyed
    /// `verificationStamps[<key>]` instead of the flat field). `None` =
    /// single-repo.
    pub repo_key: Option<String>,
    /// This target's last-verified anchor: the flat `status.lastVerified` for
    /// single-repo; the folded per-repo entry for multi (each repository
    /// catches up on its own schedule, so a fresh repo B is immediately due
    /// without repo A's recent verify deferring it).
    pub last_verified: Option<DateTime<Utc>>,
    /// Whether THIS repository holds a verifiable snapshot from this policy
    /// (#168 gate input).
    pub has_successful: bool,
    /// The DERIVED kopia source path this cell verifies (#456), passed to the
    /// identity kernel verbatim. `None` reproduces the pre-#456 identity: the
    /// governing source's own `pvc`/`nfs`/`sourcePathOverride`, and a PATHLESS
    /// identity for a zero-source legacy policy.
    pub source_path: Option<&'a str>,
    /// `Some(12-hex member tag)` for every member of a `pvcSelector` policy
    /// (#456) — including a selector currently matching exactly ONE PVC, which
    /// is deliberately not collapsed; `None` only for a non-selector source.
    /// See [`VerifyMember::member_tag`].
    ///
    /// Orthogonal to [`Self::repo_key`]: the repo dimension
    /// drives `repo_tag6`, the [`VERIFY_REPO_LABEL`] value and the projected
    /// credentials prefix (members under one (policy, repository) SHARE that
    /// Secret), while this drives only the `-m<6>` Job-name segment, the
    /// [`VERIFY_MEMBER_LABEL`] value and the stamp key's member segment.
    pub member_tag: Option<&'a str>,
}

/// What one (repository x member) verify cell asked of the reconciler.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct VerifyStepResult {
    /// The requeue this cell wants, or `None` when `spec.verification` is
    /// absent (no behavior change — the caller keeps its steady cadence).
    pub requeue: Option<Duration>,
    /// A **deep**-tier Job for this cell is in flight (just spawned, or still
    /// running). The caller must not start another member's deep Job in the
    /// same reconcile: deep members run SEQUENTIALLY because each provisions
    /// its own `deep.capacity` of scratch, so a 4-PVC policy at `500Gi` would
    /// otherwise ask the cluster for 2 TiB of ephemeral storage at once.
    /// Correctness is never at stake (the scratch volume is per-Job — an
    /// `Ephemeral` PVC or an `emptyDir`, never a shared one); this is a cost
    /// guard.
    pub deep_active: bool,
}

impl VerifyStepResult {
    /// The "verification is not configured" answer.
    fn unconfigured() -> Self {
        Self {
            requeue: None,
            deep_active: false,
        }
    }
    /// A requeue with no deep Job in flight.
    fn requeue(d: Duration) -> Self {
        Self {
            requeue: Some(d),
            deep_active: false,
        }
    }
}

/// The verification scheduling step, called by the `SnapshotPolicy` reconciler
/// (after it has confirmed the policy is non-suspended and this target's
/// repository is Ready) — once per (READY repository x verification member)
/// cell.
///
/// `deep_hold` is the sequential-deep guard: `true` once another member's deep
/// Job is in flight this reconcile, which defers this cell's deep tier (see
/// [`VerifyStepResult::deep_active`]).
///
/// `has_discovered` is the #168 escape-hatch probe result, hoisted to
/// per-TARGET by the caller so the LIST is not repeated per member.
pub async fn verify_step(
    config: &SnapshotPolicy,
    ctx: &Context,
    target: &VerifyTarget<'_>,
    namespace: &str,
    has_discovered: bool,
    deep_hold: bool,
) -> Result<VerifyStepResult> {
    let Some(verification) = config.spec.verification.as_ref() else {
        return Ok(VerifyStepResult::unconfigured());
    };
    let repo = target.repo;
    let has_successful = target.has_successful;
    let name = config.name_any();
    // #456: a fanned-out policy seeds each member's cron spread by
    // `<uid>|<path>`, so N members do not all fire in the same second (N
    // concurrent quick verifies, or a stampede of deep ones). A one-member
    // policy keeps the bare UID seed, so its slots are byte-identical.
    let seed = match target.member_tag {
        None => config.uid().unwrap_or_else(|| name.clone()),
        Some(_) => format!(
            "{}|{}",
            config.uid().unwrap_or_else(|| name.clone()),
            target.source_path.unwrap_or_default()
        ),
    };
    let now = Utc::now();
    let last_verified = target.last_verified;
    let repo6 = target.repo_key.as_deref().map(crate::naming::repo_tag6);
    // GitHub #174 item 3, both scheduling inputs: a per-cron `timezone` wins, else
    // the repository's `scheduleDefaults.timezone`, else UTC; and a per-cron
    // `jitter` wins, else `scheduleDefaults.jitter`, else no jitter.
    let repo_defaults = repo.schedule_defaults.as_ref();

    // #168 gate: never schedule a verify before a verifiable snapshot exists — the
    // tier_after catch-up would otherwise fire a Job on the first reconcile, before
    // any backup, and the mover fails hard. Unlocked once this policy has a Succeeded
    // snapshot OR its repo already carries discovered (adopted) or replicated
    // snapshots (a replication DEST repo holding only copies is not empty). The
    // probe itself ([`discovered_identities`]) is hoisted to per-target by
    // the caller — it is a per-REPOSITORY fact, so repeating it per member would
    // multiply the LIST by the member count for no new information.
    let unlocked = verification_unlocked(has_successful, has_discovered);

    let Some((tier, slot)) = due_tier(
        verification,
        &seed,
        last_verified,
        now,
        repo_defaults,
        unlocked,
    ) else {
        if !unlocked {
            tracing::debug!(
                policy = %name,
                "verification waiting for the first successful backup"
            );
        }
        return Ok(VerifyStepResult::requeue(idle_requeue(
            verification,
            &seed,
            last_verified,
            now,
            repo_defaults,
            unlocked,
        )));
    };

    // Sequential deep tier: another member's deep Job is already running this
    // reconcile, so hold this one rather than provisioning a second scratch
    // volume of `deep.capacity` alongside it. Re-evaluated on the prompt
    // running cadence, so the held member starts as soon as the first finishes.
    if tier == VerifyTierKind::Deep && deep_hold {
        tracing::debug!(
            policy = %name,
            member = target.member_tag.unwrap_or("<single>"),
            "deep verification waiting: another member's deep Job is running (one at a time)"
        );
        return Ok(VerifyStepResult {
            requeue: Some(REQUEUE_RUNNING),
            deep_active: true,
        });
    }

    let site = verify_site(ctx, repo)?;
    let uid = config.uid().unwrap_or_default();
    let job_name = verify_job_name(
        &verify_name_key(&site, namespace, &name),
        tier,
        slot,
        repo6.as_deref(),
        target.member_tag,
    );
    let job_api: Api<Job> = Api::namespaced(ctx.client.clone(), site.namespace(namespace));
    match job_api.get_opt(&job_name).await? {
        Some(job) if site.is_foreign(&job.metadata, io::is_policys(&job.metadata, &uid)) => {
            Err(Error::MissingDependency(verify_job_conflict_message(
                site.namespace(namespace),
                &job_name,
            )))
        }
        Some(job) => match job_terminal_state(&job) {
            // Success: the mover stamped lastVerified; sleep until the next slot.
            // The terminal Job (its env carries the whole run spec) self-reaps
            // via its TTL — it is the slot-handled marker until then.
            Some(true) => Ok(VerifyStepResult::requeue(
                next_verify_wakeup(verification, &seed, Some(now), now, repo_defaults)
                    .min(REQUEUE_CAP),
            )),
            // Failure: the failed Job lingers to its TTL as the bounded-retry
            // backoff (and keeps the pod logs).
            Some(false) => Ok(VerifyStepResult::requeue(REQUEUE_FAILED)),
            None => Ok(VerifyStepResult {
                requeue: Some(REQUEUE_RUNNING),
                deep_active: tier == VerifyTierKind::Deep,
            }),
        },
        None => {
            spawn_if_slot_free(
                config,
                ctx,
                target,
                (namespace, &site),
                &job_api,
                (&name, &job_name),
                verification,
                tier,
                slot,
                repo6.as_deref(),
            )
            .await
        }
    }
}

/// The single-flight check + spawn for a slot that has no Job yet — the
/// `None` arm of [`verify_step`]'s per-slot lookup, extracted so `verify_step`
/// stays under the cognitive-complexity ratchet.
#[allow(clippy::too_many_arguments)]
async fn spawn_if_slot_free(
    config: &SnapshotPolicy,
    ctx: &Context,
    target: &VerifyTarget<'_>,
    place: (&str, &io::RepoJobSite),
    job_api: &Api<Job>,
    names: (&str, &str),
    verification: &Verification,
    tier: VerifyTierKind,
    slot: DateTime<Utc>,
    repo6: Option<&str>,
) -> Result<VerifyStepResult> {
    let (policy_name, job_name) = names;
    let (namespace, site) = place;
    let uid = config.uid().unwrap_or_default();
    let held = VerifyStepResult {
        requeue: Some(REQUEUE_RUNNING),
        deep_active: tier == VerifyTierKind::Deep,
    };
    // The deep tier's single-flight is member-AGNOSTIC but tier-SCOPED
    // ([`job_blocks_cell`]): that is what makes deep members sequential ACROSS
    // reconciles and operator restarts rather than only within one pass, while
    // an unrelated member's short QUICK run never defers the drill.
    if has_active_verify_job(
        job_api,
        (site, &uid),
        policy_name,
        repo6,
        tier,
        target.member_tag,
    )
    .await?
    {
        return Ok(held);
    }
    spawn_verify_job(
        config,
        ctx,
        target,
        (namespace, site),
        policy_name,
        job_name,
        verification,
        tier,
        slot,
    )
    .await?;
    tracing::info!(
        policy = %policy_name,
        ?tier,
        repo = target.repo_key.as_deref().unwrap_or("<single>"),
        member = target.member_tag.unwrap_or("<single>"),
        source_path = target.source_path.unwrap_or("<identity-derived>"),
        slot = %slot.to_rfc3339(),
        "spawned verification Job"
    );
    Ok(held)
}

/// Build + apply the per-slot verification mover Job.
#[allow(clippy::too_many_arguments)]
async fn spawn_verify_job(
    config: &SnapshotPolicy,
    ctx: &Context,
    target: &VerifyTarget<'_>,
    place: (&str, &io::RepoJobSite),
    policy_name: &str,
    job_name: &str,
    verification: &Verification,
    tier: VerifyTierKind,
    slot: DateTime<Utc>,
) -> Result<()> {
    // `namespace` is the policy's: the identity and the status the mover
    // patches live there. `job_ns` is where the Job, its ServiceAccount and the
    // repository credentials are.
    let (namespace, site) = place;
    let job_ns = site.namespace(namespace);
    let repo = target.repo;
    let work_spec = build_verify_work_spec(
        config,
        repo,
        namespace,
        policy_name,
        verification,
        tier,
        target.repo_key.clone(),
        target.source_path,
        stamp_key(target.repo_key.as_deref(), target.member_tag),
    )?;

    let mut labels = BTreeMap::new();
    labels.insert(COMPONENT_LABEL.to_string(), VERIFY_COMPONENT.to_string());
    labels.insert(VERIFY_INSTANCE_LABEL.to_string(), policy_name.to_string());
    // #456 fan-out: label the member so the per-member single-flight can tell
    // sibling members apart client-side. Present for every `pvcSelector`
    // member (a one-match selector included); absent only for a non-selector
    // source, whose label set therefore stays byte-identical.
    if let Some(m6) = target.member_tag {
        labels.insert(VERIFY_MEMBER_LABEL.to_string(), m6.to_string());
    }
    // Multi-repo: scope the single-flight selector per (policy, repository) so
    // the N per-repo verifies run concurrently while each repository still gets
    // at most one Job. Single-repo Jobs deliberately stay unlabeled, matching
    // in-flight Jobs from older operators.
    if let Some(r6) = target.repo_key.as_deref().map(crate::naming::repo_tag6) {
        labels.insert(VERIFY_REPO_LABEL.to_string(), r6);
    }
    let mut annotations = BTreeMap::new();
    annotations.insert(VERIFY_SLOT_ANNOTATION.to_string(), slot.to_rfc3339());

    // Filesystem repos need the repo volume mounted; object stores reach the backend
    // over the network. Mounted read-write (verify reads, deep restore writes scratch).
    let repo_volume =
        io::filesystem_repo_mount_source(&repo.backend).map(|source| VolumeMountSpec {
            source,
            mount_path: io::filesystem_repo_path(&repo.backend).unwrap_or_default(),
            read_only: false,
        });
    let owner = io::owner_ref_for(config, "SnapshotPolicy")?;

    let mover_identity = crate::snapshot::repo_job_identity(ctx, site, namespace, repo).await?;
    mover_identity.decorate_labels(&mut labels);

    // Per-repo creds prefix for multi (`<policy>-vfy-<r6>`): N concurrent
    // per-repo verifies must never share a projected-Secret name for different
    // repositories. Single-repo keeps the classic `<policy>-vfy` prefix so
    // projected Secret names stay byte-identical.
    let creds_prefix = match target.repo_key.as_deref().map(crate::naming::repo_tag6) {
        Some(r6) => io::CredsPrefix::verification_for_repo(policy_name, &r6),
        None => io::CredsPrefix::verification(policy_name),
    };
    // A central mover reads the Secret(s) in the operator namespace, where a
    // ClusterRepository keeps them. Projection is off there: a projected copy
    // must be owned by a CR in the Job's namespace.
    let creds = io::resolve_mover_creds_for(
        &ctx.client,
        job_ns,
        &creds_prefix,
        &owner,
        repo,
        match site {
            io::RepoJobSite::InNamespace => config
                .spec
                .credential_projection
                .as_ref()
                .is_some_and(|p| p.enabled),
            io::RepoJobSite::Central { .. } => false,
        },
        io::repo_kind_str(target.rref.kind),
        &target.rref.name,
    )
    .await?;
    if creds.projected > 0 {
        ctx.metrics.inc_secrets_projected(job_ns, creds.projected);
    }
    let creds_secrets = io::repo_creds(creds.names, &repo.encryption);

    // The verify mover inherits the repository's moverDefaults (security context,
    // placement, resources, TTL, cache) merged under the recipe's mover (ADR-0004
    // §1/§2). The cache *volume* is resolved separately below (verify never attaches
    // the backup's persistent cache PVC); the cache *budgets* ride the work-spec.
    let resolved_mover = kopiur_api::common::resolve_mover(
        repo.mover_defaults.as_ref(),
        config
            .spec
            .mover
            .as_ref()
            .and_then(|m| m.security_context.as_ref()),
        config
            .spec
            .mover
            .as_ref()
            .and_then(|m| m.pod_security_context.as_ref()),
        config
            .spec
            .mover
            .as_ref()
            .and_then(|m| m.resources.as_ref()),
        config.spec.mover.as_ref().and_then(|m| m.cache.as_ref()),
        config
            .spec
            .mover
            .as_ref()
            .and_then(|m| m.ttl_seconds_after_finished),
    );
    let limits = JobLimits {
        ttl_seconds_after_finished: resolved_mover
            .ttl_seconds_after_finished
            .or(Some(VERIFY_JOB_TTL_SECS)),
        ..JobLimits::default()
    };
    central_privilege_gate(ctx, config, &resolved_mover, namespace, site).await?;

    let inputs = MoverJobInputs {
        name: job_name,
        namespace: job_ns,
        owner,
        work_spec: &work_spec,
        image: &ctx.mover_image,
        image_pull_policy: ctx.mover_pull_policy(),
        image_pull_secrets: &ctx.mover_image_pull_secrets,
        limits,
        resources: resolved_mover.resources.clone(),
        security_context: resolved_mover.security_context.clone(),
        pod_security_context: resolved_mover.pod_security_context.clone(),
        node_selector: resolved_mover.node_selector.clone(),
        tolerations: resolved_mover.tolerations.clone(),
        affinity: resolved_mover.affinity.clone(),
        // moverDefaults.podLabels/podAnnotations, applied to EVERY mover pod
        // (podLabels also to the Job; podAnnotations pod-only).
        pod_labels: resolved_mover.pod_labels.clone(),
        pod_annotations: resolved_mover.pod_annotations.clone(),
        labels,
        source_volume: None,
        repo_volume,
        creds_secrets,
        result_configmap: None,
        service_account: mover_identity.service_account.as_deref(),
        passthrough_env: ctx.mover_env_passthrough.clone(),
        extra_env: Vec::new(),
        annotations,
        // Inherit moverDefaults.cache (overlaid by the recipe's mover.cache) for the
        // kopia cache volume — but always per-run ephemeral, never the backup's warm
        // persistent PVC (see `verify_cache_volume`). Same `effective_cache` source as
        // the cache budgets in `build_verify_work_spec`.
        cache_volume: crate::cache::verify_cache_volume(
            crate::cache::effective_cache(
                repo,
                config.spec.mover.as_ref().and_then(|m| m.cache.as_ref()),
            )
            .as_ref(),
        ),
        // Deep verify restores into DEEP_SCRATCH_PATH; mount a writable volume there
        // (sized PVC if `capacity` is set, else emptyDir). Quick verify needs none.
        scratch_volume: match tier {
            VerifyTierKind::Deep => verification
                .deep
                .as_ref()
                .map(|deep| scratch_volume(crate::cache::effective_scratch(repo, deep).as_ref())),
            VerifyTierKind::Quick => None,
        },
        readiness_exec: None,
    };
    let mut job = jobs::build_job(&inputs)?;
    match site {
        io::RepoJobSite::InNamespace => {}
        // No owner reference can cross namespaces: the policy's UID label
        // stands in for it, and the policy's finalizer deletes the Job.
        io::RepoJobSite::Central { .. } => io::mark_central_policy(
            &mut job.metadata,
            namespace,
            policy_name,
            &config.uid().unwrap_or_default(),
        ),
    }
    io::apply_mover_objects(&ctx.client, job_ns, job_name, None, &job).await?;
    Ok(())
}

/// Where this repository's verification Jobs run. A `Central` repository on an
/// install that cannot run movers centrally parks the policy with the reason:
/// verification never falls back to the workload namespace, which is where a
/// `Central` repository promises to keep its credentials out of.
fn verify_site(ctx: &Context, repo: &ResolvedRepository) -> Result<io::RepoJobSite> {
    io::RepoJobSite::of(
        repo.kind,
        repo.execution,
        ctx.operator_namespace.as_deref(),
        matches!(ctx.watch_scope, crate::config::WatchScope::Namespaced(_)),
    )
    .map_err(|(_, message)| {
        Error::Validation(format!(
            "verification cannot run: {message}. Verification retries on the next reconcile"
        ))
    })
}

/// **Pure.** The policy segment of a verify Job's name. A central Job shares
/// the operator namespace with the Jobs of every other namespace, so its
/// segment also carries a hash of the policy's namespace and name: two
/// same-named policies then never share a slot's Job.
fn verify_name_key(site: &io::RepoJobSite, namespace: &str, policy: &str) -> String {
    match site {
        io::RepoJobSite::InNamespace => policy.to_string(),
        io::RepoJobSite::Central { .. } => {
            format!("{policy}-{}", short_hash(&format!("{namespace}/{policy}")))
        }
    }
}

/// The message for a verify Job name that another owner already holds.
fn verify_job_conflict_message(namespace: &str, job: &str) -> String {
    format!(
        "Job `{namespace}/{job}` already exists and belongs to a different SnapshotPolicy, so \
         this verification will not use it. It is usually the remains of a deleted policy of \
         the same name, and it expires by its TTL. Fix: wait for it to be deleted, or delete it"
    )
}

/// A central verify pod runs in the operator namespace with the security
/// context the policy authored. An elevated one needs the opt-in of both
/// namespaces, exactly as a central backup does: the workload namespace cannot
/// consent to a privileged pod in the operator namespace.
async fn central_privilege_gate(
    ctx: &Context,
    config: &SnapshotPolicy,
    resolved_mover: &kopiur_api::common::ResolvedMover,
    namespace: &str,
    site: &io::RepoJobSite,
) -> Result<()> {
    let io::RepoJobSite::Central { namespace: central } = site else {
        return Ok(());
    };
    let privileged_mode = config.spec.mover.as_ref().and_then(|m| m.privileged_mode);
    if !kopiur_api::common::requires_privilege_resolved(
        Some(&resolved_mover.security_context),
        resolved_mover.pod_security_context.as_ref(),
        privileged_mode,
    ) {
        return Ok(());
    }
    match io::privileged_opt_in_missing(&ctx.client, namespace, central).await? {
        None => Ok(()),
        Some(gate_ns) => Err(Error::BlockedOnGrant(format!(
            "verification of SnapshotPolicy `{namespace}/{}` asks for an elevated mover, and \
             namespace `{gate_ns}` has not opted in to privileged movers. Under \
             `execution.mode: Central` the verify pod runs in the operator namespace, so that \
             namespace must opt in as well as the policy's. Fix: remove the elevated \
             `securityContext` or `privilegedMode` from the mover, or annotate namespace \
             `{gate_ns}` with `{}: \"true\"`",
            config.name_any(),
            kopiur_api::consts::PRIVILEGED_MOVERS_ANNOTATION,
        ))),
    }
}

/// Build the verify mover work spec for a tier. Pure (no IO) so the tier→work-spec
/// mapping is unit-testable; the identity is the recipe's resolved source identity
/// so the deep tier restores the right snapshot.
///
/// `repository_key` is `Some(normalized repo key)` for a multi-repo policy's
/// per-repo run (metadata + the old-wire stamp fallback). `stamp_key` is the
/// `status.verificationStamps` key this run owns ([`stamp_key`]): the mover
/// then stamps that entry (a map-key merge, so concurrent cells never clobber)
/// instead of the flat `lastVerified`. `None` keeps the single-repo
/// single-member wire byte-identical.
///
/// `source_path` is the member's DERIVED kopia source path (#456), used
/// VERBATIM as the identity's path. Fallible: a policy whose CEL identity
/// cannot be resolved now PARKS with `Error::Validation` instead of silently
/// verifying a pathless sentinel that matches nothing and exits 0.
#[allow(clippy::too_many_arguments)]
pub fn build_verify_work_spec(
    config: &SnapshotPolicy,
    repo: &ResolvedRepository,
    namespace: &str,
    policy_name: &str,
    verification: &Verification,
    tier: VerifyTierKind,
    repository_key: Option<String>,
    source_path: Option<&str>,
    stamp_key: Option<String>,
) -> Result<MoverWorkSpec> {
    let tier = match tier {
        // M3 (issue #216 category sweep): quick.parallel/fileParallelism/
        // fileQueueLength/maxErrors were dormant plumbing — the workspec and kopia
        // client already supported them, but this arm hardcoded `None`, silently
        // dropping any value the user set on `verification.quick`.
        VerifyTierKind::Quick => VerifyTier::Quick(QuickVerify {
            verify_files_percent: verification.verify_files_percent,
            max_errors: verification.quick.as_ref().and_then(|q| q.max_errors),
            parallel: verification.quick.as_ref().and_then(|q| q.parallel),
            file_parallelism: verification.quick.as_ref().and_then(|q| q.file_parallelism),
            file_queue_length: verification
                .quick
                .as_ref()
                .and_then(|q| q.file_queue_length),
        }),
        VerifyTierKind::Deep => VerifyTier::Deep(DeepVerify {
            scratch_path: DEEP_SCRATCH_PATH.to_string(),
            // The mover resolves the latest snapshot for the identity itself.
            snapshot_id: None,
            parallel: verification.deep.as_ref().and_then(|d| d.parallel),
        }),
    };
    // The member's identity, so BOTH tiers scope to the right kopia source: the
    // deep tier restores that member's newest snapshot, and the quick tier's
    // `--sources` filter actually matches manifests instead of falling through
    // to a relative path and exiting 0 on zero of them (#456).
    let identity = verify_identity_for(config, namespace, repo, source_path)?;
    Ok(MoverWorkSpec {
        version: 1,
        operation: Operation::Verify(VerifyOp {
            tier,
            success_expr: verification.success_expr.clone(),
            repository_key,
            stamp_key,
        }),
        identity,
        repository: backend_to_repository_connect(&repo.backend, repo.ca_bundle_pem.clone()),
        target_ref: TargetRef {
            api_version: API_VERSION.to_string(),
            kind: "SnapshotPolicy".to_string(),
            name: policy_name.to_string(),
            namespace: namespace.to_string(),
            claim_key: None,
        },
        hook_plan: Default::default(),
        options: MoverOptions::default(),
        cache: {
            // #613: budgets fit the (always per-run) verify cache volume — the same
            // `verify_cache_volume` the Job mounts.
            let effective = crate::cache::effective_cache(
                repo,
                config.spec.mover.as_ref().and_then(|m| m.cache.as_ref()),
            );
            let volume = crate::cache::verify_cache_volume(effective.as_ref());
            crate::cache::cache_tuning(
                effective.as_ref(),
                crate::cache::configured_capacity(&volume),
            )?
        },
        throttle: io::throttle_spec(repo.mover_defaults.as_ref()),
    })
}

/// Resolve the deep-verify scratch volume from the **effective** scratch config
/// (`moverDefaults.scratch` overlaid by `verification.deep`, via
/// [`crate::cache::effective_scratch`]). Mirrors [`crate::cache::resolve_cache_volume`]'s
/// capacity gate: a sized `capacity` provisions a fresh generic ephemeral volume (a
/// PVC bound to the pod's lifetime, auto-GC'd, honoring `storageClassName`); an unset
/// `capacity` falls back to an `emptyDir` (node-ephemeral, zero-config, writable by
/// the non-root mover via the pod's `fsGroup`). Never `Pvc` — scratch is discarded
/// after each run, so a persistent PVC would be wrong. Pure (no IO): unlike the
/// cache there is no owned PVC to provision, so this is unit-testable directly.
fn scratch_volume(effective: Option<&ScratchDefaults>) -> CacheVolume {
    match effective.and_then(|s| s.capacity.clone()) {
        Some(capacity) => CacheVolume::Ephemeral {
            capacity,
            storage_class: effective.and_then(|s| s.storage_class_name.clone()),
        },
        None => CacheVolume::EmptyDir,
    }
}

/// Whether a policy's deep-verify scratch `storageClassName` is a silent no-op
/// (set, but with no effective `capacity`, so scratch is an `emptyDir` — which has
/// no StorageClass), with the actionable message to surface. Computed from the
/// **merged** `moverDefaults.scratch` + `verification.deep`
/// (via [`crate::cache::effective_scratch`]). `None` when the policy has no
/// `verification.deep` (nothing to report); `Some { ignored: false }` is the normal
/// consistent state (so the condition self-clears `True`→`False` once a capacity is
/// added — never an orphaned `True`).
pub struct ScratchStorageClassState {
    /// `true` ⇒ the storageClass is being ignored (no-op); `false` ⇒ honored/consistent.
    pub ignored: bool,
    /// Human-/machine-actionable message for the condition + Warning Event.
    pub message: String,
}

/// See [`ScratchStorageClassState`].
pub fn scratch_storage_class_state(
    repo: &ResolvedRepository,
    verification: &Verification,
) -> Option<ScratchStorageClassState> {
    let deep = verification.deep.as_ref()?;
    let effective = crate::cache::effective_scratch(repo, deep);
    let storage_class = effective
        .as_ref()
        .and_then(|s| s.storage_class_name.clone());
    let has_capacity = effective
        .as_ref()
        .and_then(|s| s.capacity.as_ref())
        .is_some();
    Some(match (storage_class, has_capacity) {
        (Some(sc), false) => ScratchStorageClassState {
            ignored: true,
            message: format!(
                "deep-verify scratch storageClassName '{sc}' is ignored without a capacity. \
                 Fix: set verification.deep.capacity or moverDefaults.scratch.capacity"
            ),
        },
        _ => ScratchStorageClassState {
            ignored: false,
            message: "deep-verify scratch volume configuration is consistent".to_string(),
        },
    })
}

/// The controller-side fold of per-repo verification state (#368): the
/// authoritative `status.verification` Vec + flat `lastVerified`, derived from
/// the CURRENT repository set, the previous Vec, and the movers' entry-keyed
/// `verificationStamps`.
#[derive(Debug, Clone, PartialEq)]
pub struct FoldedVerification {
    /// One entry per CURRENT repository, in spec order — entries for
    /// repositories no longer in the spec are PRUNED (audit m10: a stale entry
    /// would pin the flat MIN forever).
    pub entries: Vec<kopiur_api::snapshot_policy::RepoVerification>,
    /// The flat `status.lastVerified` for the multi-repo shape: the MINIMUM
    /// across the current repositories' timestamps — "everything is verified
    /// as of T" — and `None` until EVERY current repository has verified at
    /// least once (a partially-verified fleet must not display a reassuring
    /// timestamp).
    pub flat: Option<String>,
}

/// **Pure.** Fold the movers' entry-keyed stamps into the per-repo Vec the
/// controller owns (single writer: movers only ever merge-patch their own
/// `verificationStamps[<key>]` — a map key merge that cannot clobber a sibling
/// — and this fold is the only writer of `verification` itself).
///
/// Design note (the race the plan demands a decision on): SSA with per-entry
/// managers was rejected because `verification` is keyed by the `repository`
/// SUB-OBJECT, which cannot be an `x-kubernetes-list-map-keys` key (map keys
/// must be scalars), so per-entry SSA merging would have forced a redundant
/// scalar key field into the user-facing API. The stamp map gets the same
/// clobber-freedom from plain RFC 7396 map-key merging with no API distortion;
/// the race test lives in `kopiur-mover`'s
/// `concurrent_per_repo_stamps_both_survive_merge_patching` (write side) and
/// [`tests::fold_folds_both_concurrent_stamps`] (read side).
///
/// Per-repo timestamps are monotonic: an entry's `lastVerified` only advances
/// (`max` of the prior entry and the stamp), so re-reading a stale stamp is
/// idempotent and stamps never need deleting on consumption — only a repo's
/// REMOVAL from the spec prunes its entry (and its stamp key, by the caller
/// writing the pruned map back).
pub fn fold_verification(
    current: &[(kopiur_api::common::RepositoryRef, String)],
    existing: &[kopiur_api::snapshot_policy::RepoVerification],
    stamps: &BTreeMap<String, String>,
    members: &[String],
    ns: &str,
) -> FoldedVerification {
    use kopiur_api::snapshot_policy::RepoVerification;
    let entries: Vec<RepoVerification> = current
        .iter()
        .map(|(rref, key)| RepoVerification {
            repository: rref.clone(),
            last_verified: repo_cell_min(existing, stamps, members, key, ns),
        })
        .collect();
    let flat = entries
        .iter()
        .map(|e| e.last_verified.as_deref())
        .collect::<Option<Vec<_>>>()
        .and_then(|all| all.into_iter().min_by_key(|ts| rfc3339_or_min(ts)))
        .map(str::to_string);
    FoldedVerification { entries, flat }
}

/// **Pure.** One repository's folded `lastVerified`: the MIN over its member
/// cells (#456), or its single repo-keyed stamp when the policy does not fan
/// out.
///
/// The no-member arm keeps the #368 monotonic `max(prior entry, stamp)` so a
/// re-read stale stamp is idempotent. The member arm deliberately does NOT
/// carry the prior entry forward: a repository whose member set GREW is
/// genuinely no longer fully verified, and pinning the old (higher) value would
/// make a partially-verified repository look complete — the exact class of lie
/// #456 was.
fn repo_cell_min(
    existing: &[kopiur_api::snapshot_policy::RepoVerification],
    stamps: &BTreeMap<String, String>,
    members: &[String],
    key: &str,
    ns: &str,
) -> Option<String> {
    if members.is_empty() {
        let prior = existing
            .iter()
            .find(|e| kopiur_api::common::repo_key(&e.repository, ns) == key)
            .and_then(|e| e.last_verified.as_deref());
        return later_rfc3339(prior, stamps.get(key).map(String::as_str));
    }
    members
        .iter()
        .map(|m| {
            stamp_key(Some(key), Some(m))
                .and_then(|k| stamps.get(&k))
                .map(String::as_str)
        })
        .collect::<Option<Vec<_>>>()
        .and_then(|all| all.into_iter().min_by_key(|ts| rfc3339_or_min(ts)))
        .map(str::to_string)
}

/// **Pure.** The later of two RFC3339 timestamps (an unparseable side loses to
/// a parseable one; both unparseable/absent → `None`).
fn later_rfc3339(a: Option<&str>, b: Option<&str>) -> Option<String> {
    match (a, b) {
        (Some(a), Some(b)) => {
            if rfc3339_or_min(a) >= rfc3339_or_min(b) {
                Some(a.to_string())
            } else {
                Some(b.to_string())
            }
        }
        (Some(one), None) | (None, Some(one)) => Some(one.to_string()),
        (None, None) => None,
    }
}

/// RFC3339 → `DateTime<Utc>`, with an unparseable value sorting first (so it
/// never wins a `max` and never anchors a `min` reassuringly late).
fn rfc3339_or_min(s: &str) -> DateTime<Utc> {
    DateTime::parse_from_rfc3339(s)
        .map(|dt| dt.with_timezone(&Utc))
        .unwrap_or(DateTime::<Utc>::MIN_UTC)
}

/// Resolve the identity for ONE verify cell, reusing the SAME kernel entry point
/// the #443 restore fan-out uses ([`crate::snapshot_policy::config_identity_for_path`]).
///
/// `path: Some(_)` is the member's derived kopia source path, fed in as a
/// `sourcePathOverride` so the identity kernel uses it VERBATIM instead of
/// re-deriving `/pvc/<name>` from the FIRST source's PVC name — which for a
/// `pvcSelector` policy derived nothing at all, leaving the pathless
/// `user@host:` filter behind #456.
///
/// `path: None` is the pre-#456 shape, byte-for-byte: the governing source's
/// own `pvc`/`nfs`/`sourcePathOverride`, and a PATHLESS identity for a
/// zero-source legacy policy (`config_identity_for_path`'s `/data` fallback
/// only applies when the policy HAS sources, which is the same fallback the
/// backup mover takes).
///
/// **Two documented behaviour changes** relative to the old `verify_identity`:
///
/// 1. A policy that has sources but derives no path resolves `/data` rather
///    than `""` — the path the BACKUP actually recorded it under.
/// 2. A failed identity resolution (a CEL `usernameExpr`/`hostnameExpr` that
///    cannot render) now PROPAGATES as `Error::Validation` and parks the
///    policy. It used to be masked as a `kopiur-verify@<ns>:` sentinel with an
///    empty path, i.e. a run that verified nothing and reported success.
fn verify_identity_for(
    config: &SnapshotPolicy,
    namespace: &str,
    repo: &ResolvedRepository,
    path: Option<&str>,
) -> Result<ResolvedIdentity> {
    // The path reaches `IdentityInputs` through ONE derivation (#451):
    // `config_identity_for_path` prefers the caller's `path` and otherwise falls
    // back to `expand::identity_source_path`. Nothing here re-derives it from
    // `first.pvc` / `first.nfs` / `first.source_path_override`.
    //
    // That matters most for a `stream` policy, which the inline chain resolved to
    // the EMPTY path: kopia reads `user@host:` as a RELATIVE filesystem path,
    // matches no manifests, and the quick tier exits 0 — a verification that
    // passes by looking at nothing. It now verifies `/stream/<fileName>`, the path
    // the backup actually recorded.
    let r = crate::snapshot_policy::config_identity_for_path(
        config,
        namespace,
        repo.identity_defaults.as_ref(),
        path,
    )?;
    Ok(ResolvedIdentity {
        username: r.username,
        hostname: r.hostname,
        source_path: r.source_path.unwrap_or_default(),
    })
}

/// Whether the policy's resolved repository already carries **discovered**
/// (adopted) or **replicated** snapshots — the #168 verification escape hatch.
/// A cheap labeled LIST scoped by the repo-uid label plus a SET-BASED origin
/// selector (`origin in (discovered, replicated)`): discovered rows are what
/// the catalog scanner stamps on every materialized foreign snapshot
/// (`crate::catalog`), and replicated rows are the dest-side copy CRs a
/// `SnapshotReplication` mints — a destination repository holding ONLY copies
/// has verifiable content and must not look empty to this gate. `true` as soon
/// as one of either exists. The [`DiscoveredProbeScope`] (from
/// [`discovered_probe_scope`]) selects namespaced vs cluster-wide so an
/// adopted `ClusterRepository`'s scattered rows are seen. Thin IO over the
/// pure [`verification_unlocked`] gate.
async fn discovered_identities(
    client: &kube::Client,
    scope: &DiscoveredProbeScope,
    repo_uid: &str,
    wanted: &BTreeSet<IdentityKey>,
) -> Result<BTreeSet<IdentityKey>> {
    let api: Api<Snapshot> = match scope {
        DiscoveredProbeScope::Namespace(ns) => Api::namespaced(client.clone(), ns),
        DiscoveredProbeScope::ClusterWide => Api::all(client.clone()),
    };
    let selector = format!(
        "{REPOSITORY_UID_LABEL}={repo_uid},{ORIGIN_LABEL} in ({},{})",
        Origin::Discovered.label_value(),
        Origin::Replicated.label_value()
    );
    let mut found: BTreeSet<IdentityKey> = BTreeSet::new();
    let mut token: Option<String> = None;
    loop {
        let mut lp = ListParams::default()
            .labels(&selector)
            .limit(DISCOVERED_PROBE_PAGE_SIZE);
        if let Some(t) = &token {
            lp = lp.continue_token(t);
        }
        let page = api.list(&lp).await?;
        token = page.metadata.continue_.clone().filter(|t| !t.is_empty());
        // Only the WANTED identity triples are kept, never the objects, so a
        // shared repository with a large foreign catalog costs memory bounded
        // by the gated member count rather than by the catalog. Paginated
        // rather than `.limit()`ed because COMPLETENESS is load-bearing: a
        // truncated read is indistinguishable from "this identity has no
        // adopted snapshot" and would leave an adopted repository's
        // verification silently gated forever.
        found.extend(
            page.items
                .iter()
                .filter_map(|s| s.status.as_ref()?.snapshot.as_ref())
                .map(|info| identity_key(&info.identity))
                .filter(|k| wanted.contains(k)),
        );
        // Every gated member is accounted for: no later page can change an
        // answer, so stop. This does NOT weaken completeness — it only skips
        // reading rows whose identities we already have.
        if found.len() == wanted.len() || token.is_none() {
            return Ok(found);
        }
    }
}

/// **Pure.** The verification tier an existing verify Job runs, read off its
/// per-slot name.
///
/// Every shape [`verify_job_name`] has ever produced ends in
/// `-vfy-<q|d>[-<r6>][-m<m6>]-<unix>`, and nothing after the marker contains
/// another `-vfy-`, so the LAST occurrence is authoritative even for a policy
/// whose own name contains the marker. Derived from the name rather than a new
/// label precisely so it works on Jobs already in flight across an upgrade.
///
/// `None` = "cannot tell", which callers treat as blocking. There is no tier
/// label to add retroactively, so an unreadable name must never be assumed
/// harmless.
fn job_tier(job: &Job) -> Option<VerifyTierKind> {
    let (_, tail) = job.metadata.name.as_deref()?.rsplit_once("-vfy-")?;
    if tail.starts_with("q-") {
        Some(VerifyTierKind::Quick)
    } else if tail.starts_with("d-") {
        Some(VerifyTierKind::Deep)
    } else {
        None
    }
}

/// **Pure.** Whether one existing verify Job holds the single-flight slot of
/// the cell described by (`tier`, `member_tag`).
///
/// This is the client-side half of the #456 upgrade guard. The LIST selector
/// deliberately omits [`VERIFY_MEMBER_LABEL`] (see [`verify_flight_selector`]),
/// so the filtering happens here:
///
/// * a Job with **no** member label, or whose name yields no tier, blocks
///   EVERY cell. That is a Job minted by an operator that predates this
///   design — for the deep tier, letting N fresh members start beside it would
///   mean N+1 concurrent scratch restores;
/// * **quick** is per-member: only the same member's Job holds the slot, so
///   sibling quick members run concurrently. While not fanning out
///   (`member_tag: None`) any labelled Job blocks, which is conservative and
///   transient;
/// * **deep** is sequential across members, but only against other DEEP Jobs.
///   Blocking it on any in-flight QUICK Job (as the first cut did) starves the
///   drill on a wide policy: with N members and a tight quick cron the chance
///   that some quick Job is running at deep-due time scales with N, and a
///   held deep also suppresses that member's own quick (`due_tier` prefers
///   deep). The sequencing property that matters — at most one deep scratch
///   restore per (policy, repository), across reconciles and operator
///   restarts, not merely within one pass — is preserved.
fn job_blocks_cell(job: &Job, tier: VerifyTierKind, member_tag: Option<&str>) -> bool {
    match (job.labels().get(VERIFY_MEMBER_LABEL), job_tier(job)) {
        (None, _) | (_, None) => true,
        (Some(theirs), Some(job_tier)) => match tier {
            VerifyTierKind::Quick => member_tag.is_none_or(|mine| mine == theirs),
            VerifyTierKind::Deep => job_tier == VerifyTierKind::Deep,
        },
    }
}

/// **Pure.** The single-flight LIST selector for one (policy, repository)
/// scope.
///
/// It **must never** contain [`VERIFY_MEMBER_LABEL`]: a Job minted by an
/// operator predating that label would stop matching, and the reconciler would
/// spawn one fresh Job per member alongside it — for the deep tier, N+1
/// concurrent scratch restores. The member (and tier) narrowing happens
/// client-side in [`job_blocks_cell`]. Extracted as a pure function so that
/// invariant is actually asserted
/// ([`tests::the_flight_selector_never_narrows_by_member`]) rather than left to
/// a reviewer noticing a one-line change.
fn verify_flight_selector(policy_name: &str, repo6: Option<&str>) -> String {
    let mut selector =
        format!("{COMPONENT_LABEL}={VERIFY_COMPONENT},{VERIFY_INSTANCE_LABEL}={policy_name}");
    if let Some(r6) = repo6 {
        selector.push_str(&format!(",{VERIFY_REPO_LABEL}={r6}"));
    }
    selector
}

/// Thin IO: the #168 escape-hatch index for ONE repository — hoisted out of
/// [`verify_step`] by the caller so a fanned-out policy runs it once per
/// repository instead of once per (repository x member) cell.
///
/// `wanted` is [`probe_identities`]' output: which of this repository's
/// identities are still gated and therefore worth asking about. An empty set
/// skips the read entirely, with no request at all.
///
/// Probed in the repository's OWN namespace (not the policy's — `RepositoryRef`
/// allows a cross-namespace reference), or cluster-wide for a cluster-scoped
/// repository (`repo_namespace == None`), which scatters its discovered rows
/// across per-identity namespaces.
pub async fn discovered_identity_index(
    ctx: &Context,
    repo: &ResolvedRepository,
    wanted: &BTreeSet<IdentityKey>,
) -> Result<BTreeSet<IdentityKey>> {
    if wanted.is_empty() {
        return Ok(BTreeSet::new());
    }
    let scope = discovered_probe_scope(repo.repo_namespace.as_deref());
    discovered_identities(&ctx.client, &scope, &repo.owner_ref.uid, wanted).await
}

/// Whether any non-terminal verify Job holds this cell's single-flight slot.
///
/// `repo6` (a multi-repo policy's per-repo run) narrows the LIST by
/// [`VERIFY_REPO_LABEL`] so the gate is per (policy, repository) — repo A's
/// in-flight verify must not block repo B's. The single-repo shape (`None`)
/// keeps the policy-wide selector, which also matches in-flight Jobs from
/// older operators that predate the repo label.
///
/// `tier` and `member_tag` narrow further, but **client-side only**
/// ([`job_blocks_cell`]): adding either to the LIST would make a legacy
/// unlabelled Job invisible and spawn N new Jobs alongside it.
async fn has_active_verify_job(
    job_api: &Api<Job>,
    owner: (&io::RepoJobSite, &str),
    policy_name: &str,
    repo6: Option<&str>,
    tier: VerifyTierKind,
    member_tag: Option<&str>,
) -> Result<bool> {
    let (site, uid) = owner;
    let jobs = job_api
        .list(&ListParams::default().labels(&verify_flight_selector(policy_name, repo6)))
        .await?;
    // The selector is by policy NAME. In the operator namespace it also matches
    // the central Jobs of same-named policies from other namespaces, which must
    // not hold this policy's slot.
    Ok(jobs.items.iter().any(|j| {
        !site.is_foreign(&j.metadata, io::is_policys(&j.metadata, uid))
            && job_terminal_state(j).is_none()
            && job_blocks_cell(j, tier, member_tag)
    }))
}

#[cfg(test)]
mod tests;
