//! Repository-bootstrap result types + the pure "should we create?" decision.
//!
//! The mover's `BootstrapRepository` operation connects to (or creates) an
//! object-store repository the controller cannot reach in-process (ADR §5.4) and
//! reports the outcome back via a [`BootstrapResult`] written into the work-spec
//! `ConfigMap` (key [`RESULT_CONFIGMAP_KEY`]). The controller — the single writer
//! of the `Repository` status — reads it and patches `phase`/`uniqueId`/
//! `storageStats`, then materializes `origin: discovered` Snapshot CRs.
//!
//! This module is **pure data + serde** plus the create-gate decision; the kopia
//! subprocess calls and the kube `ConfigMap` PATCH live in `main.rs`.

use kopiur_api::recorded::{
    KOPIUR_META_TAG, MetaTagDecode, decode_meta_tag, encode_meta_tag, truncate_utf8,
};
use kopiur_api::{HostClass, classify_hostname};
use kopiur_kopia::{KopiaError, KopiaErrorClass, SnapshotListEntry};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

use crate::digest::{DIGEST_BUDGET_BYTES, ListedIds, SnapshotIdDigest};
use crate::status::{FailureBlock, failure_block_from_kopia};

/// The `ConfigMap` data key the bootstrap result is written under (the mover
/// writes it; the controller reads it — one definition so the contract can't
/// drift, mirroring [`crate::env::WORK_SPEC_PATH`]).
pub const RESULT_CONFIGMAP_KEY: &str = "result.json";

/// Default upper bound on snapshot entries returned for materialization (the
/// "window"). Bounds the result `ConfigMap` (etcd's ~1 MiB object limit); a
/// hidden test hook (`BootstrapRepositoryOp::max_returned_snapshots`) can lower
/// it. See [`prepare_catalog_entries`] for the full pipeline:
///
/// - It applies AFTER [`apply_foreign_prefilter`], so a busy foreign peer's
///   snapshots cannot crowd this cluster's own out of the window. A **bare**
///   hostname's entries are never prefiltered (classifying them needs a
///   namespace lookup only the controller can do) and still count against it.
/// - It applies to a FAIRLY ORDERED listing (newest first, round-robin across
///   identities — see `order_for_window`), not to kopia's raw
///   oldest-first-per-source order, so the window holds every identity's
///   newest history (issue #476).
/// - It caps only the per-entry window. The authoritative
///   [`BootstrapResult::snapshot_count`], the membership digest
///   ([`BootstrapResult::listed_ids`]) and [`BootstrapResult::logical_bytes`]
///   all cover the FULL post-prefilter listing, so the controller can still
///   expire rows whose snapshots vanished outside the window. The cap is
///   surfaced via [`BootstrapResult::snapshots_truncated`] (never silent).
pub const MAX_RETURNED_SNAPSHOTS: usize = 1000;

/// The materialization window size for one bootstrap run: the work spec's
/// test-only `max_returned_snapshots` override when set (clamped to at least 1
/// — a zero window would return nothing yet still claim a membership digest),
/// else [`MAX_RETURNED_SNAPSHOTS`]. Pure.
pub fn window_cap(max_returned_snapshots: Option<u32>) -> usize {
    match max_returned_snapshots {
        Some(n) => usize::try_from(n).unwrap_or(usize::MAX).max(1),
        None => MAX_RETURNED_SNAPSHOTS,
    }
}

/// Drop listing entries whose hostname classifies
/// [`kopiur_api::HostClass::ForeignCluster`] against `prefilter_cluster` — the
/// controller's `BootstrapRepositoryOp::catalog_foreign_prefilter_cluster`, set only
/// when cluster identity is on AND the effective `catalog.foreignSnapshots` policy is
/// `Ignore`. `None` performs no filtering (repo not in cluster-`Ignore` mode) and
/// returns `listing` unchanged. A **bare** hostname (no `.`) is never dropped here
/// even under a cluster identity — classifying it needs a namespace lookup the mover
/// cannot perform; it reaches the controller and still counts against
/// [`MAX_RETURNED_SNAPSHOTS`], where the identity-aware placement pass decides its
/// fate. Pure.
pub fn apply_foreign_prefilter(
    listing: Vec<SnapshotListEntry>,
    prefilter_cluster: Option<&str>,
) -> (Vec<SnapshotListEntry>, i64) {
    let Some(cluster) = prefilter_cluster else {
        return (listing, 0);
    };
    let mut kept = Vec::with_capacity(listing.len());
    let mut dropped = 0i64;
    for entry in listing {
        match classify_hostname(&entry.source.host, Some(cluster)) {
            HostClass::ForeignCluster { .. } => dropped += 1,
            HostClass::Bare { .. } | HostClass::OwnCluster { .. } => kept.push(entry),
        }
    }
    (kept, dropped)
}

/// What [`prepare_catalog_entries`] hands back to `run_bootstrap`: the capped,
/// slimmed materialization window plus everything the controller needs about
/// the FULL post-prefilter listing that the window alone cannot tell it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PreparedCatalog {
    /// The materialization window: fairly ordered (see
    /// [`prepare_catalog_entries`]), capped, slimmed.
    pub entries: Vec<SnapshotListEntry>,
    /// `true` when the post-prefilter listing held more than `cap` entries.
    pub truncated: bool,
    /// Entries [`apply_foreign_prefilter`] dropped before anything else ran.
    pub foreign_suffix_dropped: i64,
    /// Membership digest over EVERY post-prefilter id (not just the window) —
    /// `None` only when the listing is past the digest's ceiling.
    pub listed_ids: Option<ListedIds>,
    /// Logical bytes under management over the FULL post-prefilter listing.
    pub logical_bytes: i64,
}

/// Prepare a raw kopia listing for materialization (pure; the kopia listing IO
/// happens before this, in the mover's `run_bootstrap`):
///
/// 1. [`apply_foreign_prefilter`] — first, so a busy foreign peer can never
///    crowd this cluster's own snapshots out of the window.
/// 2. Over the FULL post-prefilter listing: the membership digest
///    ([`SnapshotIdDigest::build`] with the caller's per-run `salt`, issue #476)
///    and [`logical_bytes_under_management`]. Both must see what the cap drops.
/// 3. Order the window fairly (see `order_for_window`), THEN truncate to
///    `cap`. kopia lists grouped by source, OLDEST first within a source, so a
///    bare truncation kept the oldest history of the first-listed identities
///    and starved everything else (the second half of #476).
/// 4. Slim each returned entry (see [`slim_catalog_entry`]).
pub fn prepare_catalog_entries(
    listing: Vec<SnapshotListEntry>,
    prefilter_cluster: Option<&str>,
    cap: usize,
    salt: u64,
) -> PreparedCatalog {
    let (listing, dropped) = apply_foreign_prefilter(listing, prefilter_cluster);
    let listed_ids = SnapshotIdDigest::build(
        listing.iter().map(|e| e.id.as_str()),
        salt,
        DIGEST_BUDGET_BYTES,
    )
    .map(ListedIds::Digest);
    let logical_bytes = logical_bytes_under_management(&listing);
    let mut listing = order_for_window(listing);
    let truncated = listing.len() > cap;
    if truncated {
        listing.truncate(cap);
    }
    // Slim each returned entry to only the fields the controller materializes.
    // The prefilter above needed `source.host`; nothing downstream needs the
    // heavy `rootEntry`/`retentionReason`, so drop them here — this is what
    // actually bounds the result ConfigMap size (see [`slim_catalog_entry`]).
    let entries = listing.into_iter().map(slim_catalog_entry).collect();
    PreparedCatalog {
        entries,
        truncated,
        foreign_suffix_dropped: dropped,
        listed_ids,
        logical_bytes,
    }
}

/// Order a listing so that ANY prefix of it is a fair materialization window
/// (issue #476). Pure and deterministic.
///
/// Each entry is ranked within its identity (`user@host:path`; rank 0 = that
/// identity's newest by `end_time`, ties by `id`), then the whole listing is
/// sorted by `(rank asc, end_time desc, id asc)`. So a prefix of length `k`:
///
/// - round-robins across identities — every identity's newest snapshot comes
///   before any identity's second-newest, so a sparse identity is never
///   starved by dense ones;
/// - holds, for EACH identity, a newest-first prefix of that identity's own
///   history — the controller relies on this to fill `retain.perIdentity`
///   slots from out-of-window rows without ever displacing a window row.
///
/// This is what makes both the count cap and
/// [`enforce_result_size_budget`]'s tail trim drop the highest ranks (oldest
/// history of the busiest identities) first.
fn order_for_window(listing: Vec<SnapshotListEntry>) -> Vec<SnapshotListEntry> {
    use std::cmp::Reverse;
    fn identity(e: &SnapshotListEntry) -> (&str, &str, &str) {
        (&e.source.user_name, &e.source.host, &e.source.path)
    }
    let newest_first = |a: &SnapshotListEntry, b: &SnapshotListEntry| {
        b.end_time.cmp(&a.end_time).then_with(|| a.id.cmp(&b.id))
    };

    // Group by identity, newest first within each, and read the rank off.
    let mut by_identity: Vec<usize> = (0..listing.len()).collect();
    by_identity.sort_by(|&a, &b| {
        identity(&listing[a])
            .cmp(&identity(&listing[b]))
            .then_with(|| newest_first(&listing[a], &listing[b]))
    });
    let mut rank = vec![0usize; listing.len()];
    for pair in by_identity.windows(2) {
        let (prev, cur) = (pair[0], pair[1]);
        if identity(&listing[prev]) == identity(&listing[cur]) {
            rank[cur] = rank[prev] + 1;
        }
    }

    let mut ranked: Vec<(usize, SnapshotListEntry)> = rank.into_iter().zip(listing).collect();
    ranked.sort_by(|(ra, a), (rb, b)| {
        (ra, Reverse(a.end_time), &a.id).cmp(&(rb, Reverse(b.end_time), &b.id))
    });
    ranked.into_iter().map(|(_, e)| e).collect()
}

/// Logical bytes under management: the sum, over each distinct source PATH, of
/// the newest (max `end_time`) snapshot's `stats.total_size`.
///
/// **Must match the controller's `repository::logical_bytes_under_management`
/// exactly** (pinned by `crates/controller/tests/logical_bytes_parity.rs`): the
/// controller prefers this value over its own when present, and falls back to
/// its own over the window when not, so any drift would make
/// `storageStats.totalSizeBytes` jump between mover versions. Same key
/// (`source.path` alone — not the full identity), same tie-break (on an equal
/// `end_time` the FIRST-listed entry wins), same per-entry saturation of an
/// out-of-range `u64` to `i64::MAX`. The sum saturates too, where the
/// controller's would overflow — unreachable (≈9.2 EB) and strictly safer.
pub fn logical_bytes_under_management(listing: &[SnapshotListEntry]) -> i64 {
    use std::collections::HashMap;
    let mut newest: HashMap<&str, &SnapshotListEntry> = HashMap::new();
    for e in listing {
        let key = e.source.path.as_str();
        match newest.get(key) {
            Some(prev) if prev.end_time >= e.end_time => {}
            _ => {
                newest.insert(key, e);
            }
        }
    }
    newest
        .values()
        .map(|e| i64::try_from(e.stats.total_size).unwrap_or(i64::MAX))
        .fold(0i64, i64::saturating_add)
}

/// Byte cap on the `description` a returned entry carries on the result wire —
/// the same cap the controller applies when copying it onto the CR
/// (`catalog::DESCRIPTION_CAP_BYTES`), so the wire never carries bytes the CR
/// would drop anyway. Foreign-writer-controlled input.
pub const DESCRIPTION_WIRE_CAP_BYTES: usize = 1024;

/// Byte cap on an UNDECODABLE `kopiur-meta` value carried bounded-verbatim on
/// the wire (see [`normalize_meta_tags`]) so the controller can re-derive the
/// UnsupportedSchema/Malformed classification and aggregate-count it, without a
/// forged multi-MB tag inflating the ConfigMap.
const META_TAG_WIRE_CAP_BYTES: usize = 4096;

/// Strip the fields the controller never reads from a materialization entry,
/// keeping only what the catalog consumes (`id`, `source`, `startTime`,
/// `endTime`, `stats.totalSize`, a CAPPED `description`, and the normalized
/// `kopiur-meta` tag). Pure.
///
/// This is what actually bounds the result `ConfigMap` under etcd's ~1 MiB object
/// limit (issue #237): [`MAX_RETURNED_SNAPSHOTS`] caps the *count*, but a full
/// [`SnapshotListEntry`] serializes to ~2 KB — its `rootEntry.summ` carries an
/// **unbounded** per-file `errors` list, plus a `retentionReason` array, a
/// free-form `description`, and (foreign-writer-controlled) `tags` — so ~500
/// real-world entries already blow past 1 MiB and wedge the repository at
/// `Bootstrapped: False`. Slimmed, each entry is a few hundred bytes (+ a
/// bounded description/meta payload), so the 1000-entry cap is size-safe.
fn slim_catalog_entry(mut e: SnapshotListEntry) -> SnapshotListEntry {
    if e.description.len() > DESCRIPTION_WIRE_CAP_BYTES {
        e.description = truncate_utf8(&e.description, DESCRIPTION_WIRE_CAP_BYTES).to_string();
    }
    e.root_entry = None;
    e.retention_reason = Vec::new();
    e.tags = normalize_meta_tags(&e.tags);
    e
}

/// Normalize a raw manifest `tags` map for the result wire: raw user tags never
/// ride the ConfigMap — only the `kopiur-meta` payload survives, O(1) per entry.
///
/// - Decodable meta is RE-ENCODED canonically under the bare [`KOPIUR_META_TAG`]
///   key (compact, bounded by construction), which
///   [`kopiur_api::decode_meta_tag`] accepts on the controller side exactly like
///   the raw `tag:`-prefixed key an in-process listing carries — one decoder,
///   two wires.
/// - An undecodable value (newer schema / malformed) rides bounded-verbatim
///   ([`META_TAG_WIRE_CAP_BYTES`]) so the controller re-derives the same
///   classification and aggregate-counts it in its scan summary.
/// - Everything else (user tags, the legacy `tag:kopiur` config tag) is
///   dropped: the catalog never reads them, and they are unbounded input.
fn normalize_meta_tags(tags: &BTreeMap<String, String>) -> BTreeMap<String, String> {
    match decode_meta_tag(tags) {
        MetaTagDecode::Absent => BTreeMap::new(),
        MetaTagDecode::Decoded(meta) => {
            BTreeMap::from([(KOPIUR_META_TAG.to_string(), encode_meta_tag(&meta))])
        }
        MetaTagDecode::UnsupportedSchema { .. } | MetaTagDecode::Malformed { .. } => {
            let raw = tags
                .get(&format!("tag:{KOPIUR_META_TAG}"))
                .or_else(|| tags.get(KOPIUR_META_TAG))
                .map(String::as_str)
                .unwrap_or_default();
            BTreeMap::from([(
                KOPIUR_META_TAG.to_string(),
                truncate_utf8(raw, META_TAG_WIRE_CAP_BYTES).to_string(),
            )])
        }
    }
}

/// Conservative byte budget for the serialized `result.json` value the mover
/// writes into the bootstrap `ConfigMap`. The apiserver rejects a ConfigMap whose
/// TOTAL size exceeds ~1 MiB (etcd's object limit); `result.json` is the only data
/// key (the work-spec rides the Job env since PR #225), so this leaves ample room
/// for the object's metadata/envelope. See [`enforce_result_size_budget`].
pub const RESULT_SIZE_BUDGET_BYTES: usize = 900 * 1024;

/// Backstop for the ConfigMap 1 MiB limit (issue #237): if the serialized `result`
/// would still exceed `budget_bytes` (e.g. pathologically long identity paths, a
/// large membership digest, or a future field growth that [`slim_catalog_entry`]
/// no longer covers), drop trailing `snapshots` entries until it fits, flagging
/// [`BootstrapResult::snapshots_truncated`]. Pure and deterministic; returns the
/// (possibly trimmed) result.
///
/// It trims **only** `snapshots`. Because [`prepare_catalog_entries`] orders the
/// window fairly (every identity's newest first), the tail it drops is the
/// oldest history of the busiest identities, and what survives is still a
/// prefix of the fair window. Everything describing the FULL listing is left
/// untouched: `snapshot_count`, `logical_bytes`, and the membership digest
/// [`BootstrapResult::listed_ids`] — the digest reserves its own budget
/// ([`crate::digest::DIGEST_BUDGET_BYTES`], well under `budget_bytes`) and is
/// never trimmed, since a partial digest would read as "absent" for listed ids.
pub fn enforce_result_size_budget(
    mut result: BootstrapResult,
    budget_bytes: usize,
) -> BootstrapResult {
    let serialized_len =
        |r: &BootstrapResult| serde_json::to_string(r).map(|s| s.len()).unwrap_or(0);
    // Drop trailing entries in shrinking chunks until it fits (or none remain).
    // Re-measuring per round converges quickly since entries are near-uniform size.
    while !result.snapshots.is_empty() && serialized_len(&result) > budget_bytes {
        let len = result.snapshots.len();
        let drop = (len / 8).max(1);
        result.snapshots.truncate(len.saturating_sub(drop));
        result.snapshots_truncated = true;
    }
    result
}

/// Sentinel [`FailureBlock::kopia_error_class`] the mover writes when connect found
/// **no** repository at the backend and `spec.create.enabled` is `false`, so kopiur
/// declined to initialize one. The controller keys on this exact label
/// ([`crate::bootstrap`] is its single source of truth, shared with
/// `kopiur-controller`) to surface a dedicated, actionable `RepositoryNotInitialized`
/// condition rather than a bare kopia `NotFound`.
///
/// Deliberately **not** a [`kopiur_kopia::KopiaErrorClass`]: that enum classifies
/// kopia's *stderr*, whereas "the repo is simply absent and create is opt-out" is a
/// kopiur create-*policy* outcome, not a backend error.
pub const REPOSITORY_NOT_INITIALIZED_CLASS: &str = "RepositoryNotInitialized";

/// Stable, volatile-free actionable message for the
/// [`REPOSITORY_NOT_INITIALIZED_CLASS`] case. The controller uses it verbatim as a
/// condition message, so it must carry no per-attempt detail (no temp filenames):
/// what failed, why, and the two concrete fixes.
pub const REPOSITORY_NOT_INITIALIZED_MESSAGE: &str = "no kopia repository exists at this backend and spec.create.enabled is false. Fix: \
     set spec.create.enabled: true to create one, or point the backend at an existing \
     repository";

/// Sentinel [`FailureBlock::kopia_error_class`] the mover writes when connect found
/// **no** repository at the backend but the object has been `Ready` before (a pinned
/// `status.uniqueId`), so kopiur refuses to create a fresh empty repository over the
/// wiped one (issue #435).
///
/// The sibling of [`REPOSITORY_NOT_INITIALIZED_CLASS`], and split out from it
/// precisely because the two need OPPOSITE remediation copy: that one says "enable
/// create", which is actively wrong here — `spec.create.enabled` is usually already
/// `true`, and the real block is the never-recreate data-safety invariant. Also
/// deliberately not a [`kopiur_kopia::KopiaErrorClass`], for the same reason as its
/// sibling: this is a kopiur create-*policy* outcome, not kopia stderr.
pub const REPOSITORY_REINITIALIZE_BLOCKED_CLASS: &str = "RepositoryReinitializeBlocked";

/// The ` -n <namespace>` fragment for a `kubectl` command kopiur puts in front of
/// a user, or the empty string for a cluster-scoped object.
///
/// One producer, shared across the crate boundary (the controller's
/// `InvalidReinitializeAck` copy calls it too), because getting this wrong is not
/// cosmetic: `kubectl annotate clusterrepository shared -n kopiur-system ...`
/// simply fails, and the whole point of these messages is that the user can paste
/// them.
pub fn kubectl_namespace_flag(namespace: Option<&str>) -> String {
    namespace
        .filter(|ns| !ns.is_empty())
        .map(|ns| format!(" -n {ns}"))
        .unwrap_or_default()
}

/// The stable, volatile-free actionable message for
/// [`REPOSITORY_REINITIALIZE_BLOCKED_CLASS`] — the ONE producer of this text, shared
/// by the mover Job path and the controller's in-process bare-path connect arm.
///
/// Sharing is load-bearing, not tidiness: the controller writes it verbatim as a
/// condition message under [`patch_status_if_changed`]-style guards, so a single
/// byte of difference between the two paths would make every alternating reconcile a
/// real status write — a hot loop plus duplicate Events.
///
/// Shape rules, both deliberate:
/// * the `kubectl annotate` command comes FIRST, because Event notes are truncated
///   at 1024 bytes (`EVENT_NOTE_MAX_BYTES`) and the command is the one part that must
///   survive truncation;
/// * `namespace` is derived from the KIND by the caller (a `ClusterRepository` is
///   cluster-scoped ⇒ `None` ⇒ no `-n`), never from the work spec's `target_ref`,
///   whose namespace for a cluster repository is the OPERATOR's namespace and would
///   produce a command that does not work.
///
/// [`patch_status_if_changed`]: https://docs.rs/kopiur-controller
///
/// The ` -n <ns>` fragment comes from [`kubectl_namespace_flag`], shared with the
/// controller's `InvalidReinitializeAck` copy — every `kubectl` command kopiur
/// hands a user must scope the same way, and a cluster-scoped object must never
/// grow a `-n`.
pub fn reinitialize_blocked_message(
    kind: &str,
    name: &str,
    namespace: Option<&str>,
    unique_id: &str,
    also_spec_disabled: bool,
) -> String {
    let ns = kubectl_namespace_flag(namespace);
    let annotation = kopiur_api::consts::ALLOW_REINITIALIZE_ANNOTATION;
    let also = if also_spec_disabled {
        "; spec.create.enabled is also false and must be true"
    } else {
        ""
    };
    // `--overwrite`: the annotation is documented as safe to leave in a GitOps
    // manifest, so it is routinely already present (a stale value from the last
    // re-initialize); without the flag kubectl refuses with "already has a value"
    // and the user is sent round the loop once more. The sibling
    // `InvalidReinitializeAck` command carries it for the same reason.
    format!(
        "To re-initialize, run: kubectl annotate {kind} {name}{ns} {annotation}={unique_id} \
         --overwrite (this discards the old repository's history). No kopia repository exists \
         at this backend, but this {kind} was Ready before (status.uniqueId={unique_id}), so \
         kopiur will not create an empty one over it{also}. If the wipe was not deliberate, \
         restore the backend instead."
    )
}

/// Sentinel [`FailureBlock::kopia_error_class`] the mover writes when a seed's
/// SOURCE backend answered but holds no kopia repository at all (issue #380) —
/// a connect that classified `NotFound` with kopia's "not initialized" on
/// stderr. Almost always a mis-pointed bucket/prefix or a mirror that was never
/// written.
///
/// A sibling of [`REPOSITORY_NOT_INITIALIZED_CLASS`], and deliberately NOT a
/// [`kopiur_kopia::KopiaErrorClass`], for the same reason: the class enum
/// describes kopia's stderr, while "the seed source is not a repository" is a
/// kopiur seeding-policy outcome the controller renders as its own condition
/// reason.
pub const SEED_SOURCE_NOT_FOUND_CLASS: &str = "SeedSourceNotFound";

/// Stable, volatile-free actionable message for [`SEED_SOURCE_NOT_FOUND_CLASS`].
/// Used verbatim as a condition message, so it carries no per-attempt detail.
pub const SEED_SOURCE_NOT_FOUND_MESSAGE: &str = "spec.seed's source holds no kopia repository. Fix: point spec.seed.from at the exact \
     bucket and prefix of the repository (a RepositoryReplication mirror lives at the \
     destination's own prefix, not its parent). Retries automatically";

/// Sentinel [`FailureBlock::kopia_error_class`] for a seed source that IS a
/// kopia repository but holds zero snapshots, with `spec.seed.allowEmptySource`
/// left at its `false` default (issue #380).
///
/// Blocking `Ready` here is the point: a valid-but-empty mirror is nearly always
/// a mis-pointed source, and seeding nothing would hand back a `Ready`
/// repository with no history — the exact failure #380 exists to prevent.
pub const SEED_SOURCE_EMPTY_CLASS: &str = "SeedSourceEmpty";

/// Stable, volatile-free actionable message for [`SEED_SOURCE_EMPTY_CLASS`],
/// naming the explicit override.
pub const SEED_SOURCE_EMPTY_MESSAGE: &str = "spec.seed's source holds zero snapshots, so this repository would be Ready with no \
     history. Usually a wrong bucket/prefix or a replication that never ran. Fix: point \
     spec.seed.from at the intended mirror, or set spec.seed.allowEmptySource: true. Retries \
     automatically";

/// Sentinel [`FailureBlock::kopia_error_class`] for the case a `spec.seed` was
/// armed but the repository ends the bootstrap holding ZERO snapshots, with
/// `allowEmptySource` at its `false` default (issue #380).
///
/// This is the backstop for the one path the source-side gates cannot see. A
/// seed that dies AFTER initializing the backend — a migrate whose
/// `repository create` succeeded before the copy failed, a `sync-to` killed by
/// the Job deadline mid-copy, an OOM — leaves an initialized but empty
/// repository behind. The NEXT bootstrap's connect then SUCCEEDS, the seed
/// reports itself a documented no-op ("already initialized"), and the
/// repository would go `Ready` with no history: exactly the failure #380
/// exists to prevent, re-entered through the back door.
///
/// **Retryable under the same resume contract as [`SEED_INCOMPLETE_CLASS`]**,
/// and for the same reason: with `resume` the next bootstrap re-runs the copy
/// against the already-initialized backend instead of reporting the
/// `AlreadyInitialized` no-op, so an interrupted seed converges. Without
/// `resume` a retry would find the same initialized-and-empty repository
/// forever — so a controller that never sets it must treat this as terminal
/// rather than spin on it.
///
/// The class is kept even though `resume` makes the underlying state
/// recoverable: it is the assertion that stops a seed-armed bootstrap from
/// reporting SUCCESS over an empty repository. Refusing is what turns a silent
/// wrong answer into a visible, converging one.
pub const SEED_LEFT_EMPTY_CLASS: &str = "SeedLeftEmpty";

/// Stable, volatile-free actionable message for [`SEED_LEFT_EMPTY_CLASS`].
pub const SEED_LEFT_EMPTY_MESSAGE: &str = "spec.seed is set but this repository holds zero snapshots, usually because an earlier \
     seed attempt failed after creating it. Kopiur resumes the copy on the next bootstrap; \
     nothing at the backend should be deleted. Fix: if it recurs, raise \
     spec.seed.failurePolicy.activeDeadlineSeconds and check the bootstrap Job's pod logs, or \
     set spec.seed.allowEmptySource: true";

/// Whether a bootstrap must refuse to report success because a seed was armed
/// yet the repository ends up empty. See [`SEED_LEFT_EMPTY_CLASS`] for the
/// failure this catches. Pure.
///
/// Deliberately keyed on the OUTCOME (the repository holds nothing) rather than
/// on which seed path ran: the same refusal is correct whether the seed copied
/// nothing, was a no-op over a repository a previous attempt left behind, or
/// something else emptied it. A seed that legitimately copied an empty source
/// can only have got here with `allow_empty_source` set, which switches the
/// guard off.
pub fn seed_left_repository_empty(
    seed_armed: bool,
    allow_empty_source: bool,
    snapshot_count: i64,
) -> bool {
    seed_armed && !allow_empty_source && snapshot_count == 0
}

/// Sentinel [`FailureBlock::kopia_error_class`] for a migrate-mode seed where
/// `kopia snapshot migrate` exited 0 but the post-verify found snapshots
/// missing at the destination (issue #380).
///
/// Mandatory because kopia's per-source migration goroutines only LOG their
/// errors — a zero exit does NOT mean every snapshot arrived, so the
/// destination listing is the only honest success signal.
///
/// **Retryable, but ONLY under the resume contract.** `snapshot migrate` is
/// idempotent by `(identity, startTime)`, so a retry copies just what is still
/// missing — but a retry only *reaches* the copy if the next bootstrap runs the
/// seed again. By the time this fires the local repository EXISTS, so the next
/// connect succeeds and, without [`crate::workspec::SeedOpSpec::resume`], the
/// seed would report the `AlreadyInitialized` no-op and the repository would go
/// `Ready` carrying exactly the incomplete history this failure just refused.
///
/// The contract, therefore: **a controller that never sets `resume` must not
/// treat this class as retryable.** The controller stamps a durable
/// seed-attempt marker before creating a seeding Job and passes `resume: true`
/// while that marker exists and `status.seed.seededAt` does not (issue #380
/// stage C3). The marker is also the second lock — it is what keeps an
/// interrupted seed from being mistaken for an ordinary adoption.
pub const SEED_INCOMPLETE_CLASS: &str = "SeedIncomplete";

/// Sentinel [`FailureBlock::kopia_error_class`] for a state the mover believes
/// is unreachable having reached it anyway — a broken internal invariant, not
/// anything about the repository or its backend.
///
/// Deliberately **terminal**. Every other bootstrap failure class describes a
/// world that can change (a source that will exist later, a copy that will
/// finish), so retrying them is progress. This one describes the mover
/// disagreeing with itself: the same inputs produce the same contradiction on
/// every attempt, so a retryable classification would spin a Job every two
/// minutes forever while hiding the bug behind it. Failing terminally puts the
/// message somewhere a human reads.
pub const BOOTSTRAP_INTERNAL_INCONSISTENCY_CLASS: &str = "BootstrapInternalInconsistency";

/// The outcome of a seed that ran (or was skipped as already-initialized),
/// carried on [`BootstrapResult::seed`].
///
/// **Presence is the controller's mover-skew guard** (issue #380): when the work
/// spec armed a seed, a successful result WITHOUT this block means the mover
/// image is old enough to have silently dropped the unknown `seed` field, fallen
/// into the create fallback, and initialized an EMPTY repository. Because this
/// block is mover-authored, its presence is proof the running image understood
/// the request — so every seed-armed success path must emit one, including the
/// no-op [`SeedOutcome::already_initialized`] case.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SeedOutcome {
    /// Which copy mechanism the work spec selected. Set even when no copy ran.
    pub mode: crate::workspec::SeedModeSpec,
    /// The source rendering the controller pinned on the work spec, echoed back
    /// verbatim for `status.seed.source` (see
    /// [`crate::workspec::SeedOpSpec::source_description`] for why the mover
    /// does not re-derive it).
    pub source: String,
    /// `false` when the repository was ALREADY initialized and the seed was a
    /// documented no-op — the controller then reports `Seeded=True` with reason
    /// `AlreadyInitialized` rather than `Seeded`, and leaves `status.seed`
    /// counts unset.
    #[serde(default)]
    pub performed: bool,
    /// Snapshots observed at the SOURCE when the seed ran. `None` on the
    /// already-initialized no-op (nothing was opened). Zero is only ever
    /// recorded when `allowEmptySource` permitted it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub snapshot_count: Option<i64>,
    /// Snapshots PRESENT at this repository after the copy — migrate mode only.
    /// A blob copy moves storage, not manifests, so it leaves this unset and the
    /// controller reports the post-seed catalog listing instead.
    ///
    /// **Cumulative, not per-run.** On a first seed the repository was empty
    /// beforehand, so "present now" and "copied by this run" are the same
    /// number. On a RESUME
    /// ([`crate::workspec::SeedOpSpec::resume`]) it includes what the
    /// interrupted attempt had already moved. Chosen deliberately: the question
    /// `status.seed.snapshotsCopied` should answer is "how much of the source is
    /// here now", which stays meaningful across however many attempts a recovery
    /// took — a per-run delta would report a small number on the very run that
    /// finished the job.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub snapshots_copied: Option<i64>,
}

impl SeedOutcome {
    /// The no-op outcome: a seed was armed, but the initial connect SUCCEEDED,
    /// so the repository was already initialized and nothing was copied.
    /// Emitted rather than omitted so the controller's mover-skew guard sees an
    /// acknowledgment — see the type docs.
    pub fn already_initialized(mode: crate::workspec::SeedModeSpec, source: String) -> Self {
        SeedOutcome {
            mode,
            source,
            performed: false,
            snapshot_count: None,
            snapshots_copied: None,
        }
    }

    /// The outcome of a seed that actually copied data.
    pub fn performed(
        mode: crate::workspec::SeedModeSpec,
        source: String,
        snapshot_count: i64,
        snapshots_copied: Option<i64>,
    ) -> Self {
        SeedOutcome {
            mode,
            source,
            performed: true,
            snapshot_count: Some(snapshot_count),
            snapshots_copied,
        }
    }
}

/// What the mover should do about initializing the repository, after its first
/// bootstrap connect. Closed enum + exhaustive `match`: a new outcome cannot
/// compile until every caller accounts for it, which for backup software is the
/// difference between a declined create and a silently emptied repository.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BootstrapInitAction {
    /// The repository is connected and usable as-is — initialize nothing and
    /// carry on with the rest of the bootstrap. The ordinary connect-to-existing
    /// outcome, and the one a standing (non-resuming) `spec.seed` gets on an
    /// already-initialized repository.
    Proceed,
    /// Do not initialize anything — report the failure. Covers a repository
    /// that exists but cannot be opened, a backend that denied or could not be
    /// reached, and the create/seed opt-outs.
    Fail,
    /// Initialize an EMPTY repository here (`kopia repository create`), the
    /// pre-#380 `spec.create.enabled` fallback.
    Create,
    /// Run `spec.seed`: either initializing this repository from its source, or
    /// — when `resume` is set and the backend is already initialized —
    /// finishing a copy a previous attempt started.
    Seed,
}

/// The create permission a bootstrap carries — WHY `create` is allowed, not
/// just whether. Closed, so the create arm of [`bootstrap_init_action`] cannot
/// treat the two grants alike (review wave 2, finding 1b).
///
/// The controller grants create for two very different reasons. On a FIRST
/// bootstrap (`spec.create.enabled`, no pinned `uniqueId`) any miss the connect
/// cannot explain is fair game: kopia's own `create` refuses to overwrite an
/// existing repository, and there is no history to lose. Under a valid
/// `allow-reinitialize` ack the situation is the opposite: the repository WAS
/// once `Ready`, the ack says "the backend is empty, make a new one", and the
/// one thing that must never happen is creating somewhere the ack did not mean —
/// an unbound NFS mount, a wrong bucket prefix, a path that is simply not there.
/// Those all classify `NotFound` too. So [`ReinitAck`](Self::ReinitAck) creates
/// ONLY on a `NotFound` whose stderr carries kopia's "repository not initialized"
/// (the backend answered, and holds no repository), and declines everything else
/// with the connect's real class.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CreateGrant {
    /// Create is not permitted on this launch (spec opt-out, or a once-`Ready`
    /// pin with no valid ack).
    Denied,
    /// The ordinary first-bootstrap permission (`spec.create.enabled` on a
    /// never-bootstrapped repository).
    Enabled,
    /// Create is permitted ONLY because a valid, armed `allow-reinitialize` ack
    /// is present. Narrower than [`Enabled`](Self::Enabled): see the type docs.
    ReinitAck,
}

impl CreateGrant {
    /// From the wire pair on
    /// [`BootstrapRepositoryOp`](crate::workspec::BootstrapRepositoryOp)
    /// (`auto_create`, `create_via_reinit_ack`). Total: a `via_reinit_ack` flag
    /// with `auto_create: false` is meaningless and reads as `Denied`, so a
    /// hand-edited work spec cannot conjure a permission the controller did not
    /// grant.
    pub fn from_flags(auto_create: bool, via_reinit_ack: bool) -> Self {
        match (auto_create, via_reinit_ack) {
            (false, _) => Self::Denied,
            (true, false) => Self::Enabled,
            (true, true) => Self::ReinitAck,
        }
    }
}

/// Decide how the first bootstrap connect is answered (issue #380). Pure, so
/// the whole matrix is unit-tested without kopia.
///
/// `connect_class` is `None` when the connect SUCCEEDED and `Some(class)` when
/// it failed. `uninitialized` is the caller's
/// `notfound_is_uninitialized(stderr)` verdict: a `NotFound` is only "there is
/// no repository here" when the backend ANSWERED and the format blob is absent.
/// A missing path or unbound mount also classifies `NotFound` (`no such file or
/// directory`), and treating that as an empty backend is how a mis-mounted
/// volume would get seeded — or created — over.
///
/// The rules, in order:
///
/// 1. **The connect succeeded.** The repository exists and opens.
///    * `resume` (with a seed armed) ⇒ [`Seed`](BootstrapInitAction::Seed): a
///      previous attempt started a copy and did not finish it, so re-run it
///      against the existing backend. Without this edge an interrupted seed is
///      unrecoverable by retry — the retry connects fine, reports the
///      `AlreadyInitialized` no-op, and the repository goes `Ready` with
///      partial history.
///    * otherwise ⇒ [`Proceed`](BootstrapInitAction::Proceed). A standing
///      `spec.seed` over a repository someone else initialized is the
///      documented no-op; clobbering it would be the opposite of safe.
/// 2. `AuthFailure` / `Locked` / `AccessDenied` / `PermissionDenied` ⇒
///    [`Fail`](BootstrapInitAction::Fail), whatever else is set. A repository
///    exists here that we cannot open, another writer holds it, or the backend
///    refused us. Creating would risk a second repository and seeding would
///    write another cluster's data over a state we could not even read; both
///    mask the real, fixable error.
/// 3. Seed armed ⇒ [`Seed`](BootstrapInitAction::Seed), but ONLY on a genuinely
///    uninitialized `NotFound`. Anything else — an unreachable backend, an
///    unclassified error — is [`Fail`](BootstrapInitAction::Fail): a seed is a
///    whole-repository copy, and the create fallback is deliberately NOT taken
///    behind it (falling back would produce the empty repository #380 is about).
/// 4. Otherwise the create gate, exhaustive over [`CreateGrant`]:
///    [`Enabled`](CreateGrant::Enabled) ⇒ [`Create`](BootstrapInitAction::Create)
///    (the pre-#380 fallback; kopia's own `create` refuses to overwrite an
///    existing repository, so this can never smash data);
///    [`ReinitAck`](CreateGrant::ReinitAck) ⇒ `Create` ONLY on a `NotFound`
///    with the "not initialized" proof, else [`Fail`](BootstrapInitAction::Fail)
///    — the ack means "the backend is empty", and a plain `NotFound` (unbound
///    mount, wrong prefix) is not that; [`Denied`](CreateGrant::Denied) ⇒ `Fail`.
///
/// [`should_attempt_create`] is exactly this function's `Create` arm, kept as
/// the narrow published predicate.
///
/// ```
/// use kopiur_kopia::KopiaErrorClass;
/// use kopiur_mover::bootstrap::{BootstrapInitAction, CreateGrant, bootstrap_init_action};
///
/// // An acked re-initialize creates only where the backend PROVED empty…
/// assert_eq!(
///     bootstrap_init_action(false, false, CreateGrant::ReinitAck, Some(KopiaErrorClass::NotFound), true),
///     BootstrapInitAction::Create
/// );
/// // …and declines a plain NotFound (a missing mount is not a wiped repository).
/// assert_eq!(
///     bootstrap_init_action(false, false, CreateGrant::ReinitAck, Some(KopiaErrorClass::NotFound), false),
///     BootstrapInitAction::Fail
/// );
/// // Connect succeeded, nothing to do.
/// assert_eq!(
///     bootstrap_init_action(false, false, CreateGrant::Enabled, None, false),
///     BootstrapInitAction::Proceed
/// );
/// // Connect succeeded, a seed is armed but not resuming: the documented no-op.
/// assert_eq!(
///     bootstrap_init_action(true, false, CreateGrant::Denied, None, false),
///     BootstrapInitAction::Proceed
/// );
/// // Connect succeeded and we are RESUMING an interrupted seed: run it anyway.
/// assert_eq!(
///     bootstrap_init_action(true, true, CreateGrant::Denied, None, false),
///     BootstrapInitAction::Seed
/// );
/// // No seed, create enabled, repo genuinely absent ⇒ create an empty one.
/// assert_eq!(
///     bootstrap_init_action(false, false, CreateGrant::Enabled, Some(KopiaErrorClass::NotFound), true),
///     BootstrapInitAction::Create
/// );
/// // Seed armed on the same miss ⇒ seed instead; create is never the fallback.
/// assert_eq!(
///     bootstrap_init_action(true, false, CreateGrant::Enabled, Some(KopiaErrorClass::NotFound), true),
///     BootstrapInitAction::Seed
/// );
/// // A NotFound that is a missing mount, not an empty backend ⇒ never touch it.
/// assert_eq!(
///     bootstrap_init_action(true, false, CreateGrant::Enabled, Some(KopiaErrorClass::NotFound), false),
///     BootstrapInitAction::Fail
/// );
/// // A repository we cannot open is never recreated and never seeded over.
/// assert_eq!(
///     bootstrap_init_action(true, true, CreateGrant::Enabled, Some(KopiaErrorClass::AuthFailure), true),
///     BootstrapInitAction::Fail
/// );
/// ```
pub fn bootstrap_init_action(
    seed_armed: bool,
    resume: bool,
    grant: CreateGrant,
    connect_class: Option<KopiaErrorClass>,
    uninitialized: bool,
) -> BootstrapInitAction {
    // The create arm, exhaustive over the grant. `ReinitAck` is the narrow one:
    // the human said "the backend is empty" — creating anywhere that has not
    // PROVED empty (kopia's own "not initialized" on stderr) would put a fresh
    // repository on an unbound mount or under a wrong prefix, and then re-pin
    // it as the real one. `proven_empty` is only ever true for a `NotFound`.
    let create_or_fail = |proven_empty: bool| match grant {
        CreateGrant::Enabled => BootstrapInitAction::Create,
        CreateGrant::ReinitAck => {
            if proven_empty {
                BootstrapInitAction::Create
            } else {
                BootstrapInitAction::Fail
            }
        }
        CreateGrant::Denied => BootstrapInitAction::Fail,
    };
    let Some(class) = connect_class else {
        // The connect succeeded: the repository exists and opens. Only a
        // RESUMING seed has work to do against it.
        return if seed_armed && resume {
            BootstrapInitAction::Seed
        } else {
            BootstrapInitAction::Proceed
        };
    };
    // Exhaustive, no `_ =>`: a new kopia error class must be classified here
    // before it can reach a repository-initializing decision.
    match class {
        KopiaErrorClass::AuthFailure
        | KopiaErrorClass::Locked
        | KopiaErrorClass::AccessDenied
        | KopiaErrorClass::PermissionDenied => BootstrapInitAction::Fail,
        KopiaErrorClass::NotFound => {
            if seed_armed {
                // `resume` does not gate this arm: a marker-bearing repository
                // whose backend turns out to be genuinely empty (the copy died
                // before writing the format blob, or someone cleared it) still
                // needs the seed run from the start.
                if uninitialized {
                    BootstrapInitAction::Seed
                } else {
                    BootstrapInitAction::Fail
                }
            } else {
                create_or_fail(uninitialized)
            }
        }
        KopiaErrorClass::RepositoryUnavailable
        | KopiaErrorClass::SourceError
        | KopiaErrorClass::Unknown => {
            // A seed never runs on an unclassified miss: the connect never got
            // far enough to prove anything about the backend, and a
            // whole-repository copy onto an unknown state is not a recoverable
            // mistake. An acked re-initialize never creates here either — the
            // backend has not answered "empty", so nothing is proven.
            if seed_armed {
                BootstrapInitAction::Fail
            } else {
                create_or_fail(false)
            }
        }
    }
}

/// The [`SeedOutcome`] a bootstrap whose connect SUCCEEDED must report, or
/// `None` when there is none to report.
///
/// Pure, and the testable core of the mover-skew invariant: **every seed-armed
/// SUCCESS carries a `seed` block**, the standing no-op included, because its
/// presence is what proves to the controller that this mover image understood
/// `spec.seed` at all.
///
/// * no seed armed ⇒ `None` (nothing to acknowledge).
/// * seed armed, NOT resuming ⇒ the `AlreadyInitialized` no-op: the repository
///   was initialized by someone else and must not be clobbered.
/// * seed armed and RESUMING ⇒ `None` **here**, because the seed is about to
///   actually run ([`BootstrapInitAction::Seed`]) and will report what it did.
///   Emitting the no-op alongside a real run is the one way this could report a
///   seed that never happened.
pub fn already_initialized_outcome(
    seed: Option<&crate::workspec::SeedOpSpec>,
) -> Option<SeedOutcome> {
    let seed = seed?;
    if seed.resume {
        return None;
    }
    Some(SeedOutcome::already_initialized(
        seed.mode(),
        seed.source_description.clone(),
    ))
}

/// The outcome of a bootstrap run, serialized into the work-spec `ConfigMap`.
///
/// Constructed via [`BootstrapResult::ready`] (success) or
/// [`BootstrapResult::failed`] (a [`kopiur_kopia::KopiaError`]); it round-trips
/// through serde for the controller to read back:
///
/// ```
/// use kopiur_mover::bootstrap::BootstrapResult;
///
/// let r =
///     BootstrapResult::ready(true, Some("deadbeef".into()), Some(3), vec![], false, 0, Some(7));
/// assert!(r.success && r.created);
/// assert_eq!(r.unique_id.as_deref(), Some("deadbeef"));
/// assert_eq!(r.snapshot_count, Some(3));
/// assert_eq!(r.index_blob_count, Some(7));
///
/// let json = serde_json::to_string(&r).unwrap();
/// let back: BootstrapResult = serde_json::from_str(&json).unwrap();
/// assert_eq!(back, r);
/// ```
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct BootstrapResult {
    /// Whether connect/create succeeded and the repository is usable.
    pub success: bool,
    /// `true` when this run created a new repository (vs adopting an existing
    /// one). Drives the controller's "created" vs "connected" event.
    #[serde(default)]
    pub created: bool,
    /// The repository's stable kopia unique id (on success).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub unique_id: Option<String>,
    /// Total snapshots in the repository (authoritative; not affected by the
    /// returned-entries cap OR the foreign-suffix prefilter). `None` means the
    /// listing DID NOT RUN this run (a `probe_only` bootstrap, #414 — the
    /// listing is the O(snapshots) step a health probe doesn't need): the
    /// controller must then leave `storageStats.snapshotCount` and the
    /// discovered-Snapshot catalog untouched. Never `None` on a run that
    /// listed — old movers always wrote the field, and only a new controller
    /// ever arms `probe_only`, so version skew cannot produce a false `None`
    /// on a listing run.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub snapshot_count: Option<i64>,
    /// Snapshot entries for the controller to materialize as discovered Snapshots.
    /// Empty when `scanCatalog` was off. Otherwise the fair window from
    /// [`prepare_catalog_entries`]: prefiltered, ordered newest-first round-robin
    /// across identities, capped to [`MAX_RETURNED_SNAPSHOTS`], and possibly
    /// tail-trimmed further by [`enforce_result_size_budget`]. Each identity's
    /// share is a newest-first prefix of its history (new movers only — an old
    /// mover's window is kopia's raw oldest-first order).
    #[serde(default)]
    pub snapshots: Vec<SnapshotListEntry>,
    /// `true` when `snapshots` is not the whole post-prefilter listing — it was
    /// capped to [`MAX_RETURNED_SNAPSHOTS`] or trimmed by
    /// [`enforce_result_size_budget`]. The controller then relies on
    /// `listed_ids` to decide absence.
    #[serde(default)]
    pub snapshots_truncated: bool,
    /// Entries dropped by [`apply_foreign_prefilter`] BEFORE the
    /// [`MAX_RETURNED_SNAPSHOTS`] cap was applied (multi-cluster shared repo). `0`
    /// when the prefilter was off (`catalog_foreign_prefilter_cluster: None`). The
    /// controller's total foreign count is this value PLUS its own controller-side
    /// `ForeignIgnored`/foreign-classified decisions over the (already-filtered)
    /// returned entries — never double-counted, since a dropped entry never
    /// reaches the controller at all. Absent on old work-mover results (serde
    /// default).
    #[serde(default)]
    pub foreign_suffix_dropped: i64,
    /// Membership set over EVERY listed snapshot id — after the foreign-suffix
    /// prefilter, BEFORE the materialization cap (issue #476). Written on every
    /// `scan_catalog` run, so the controller can tell an id that fell outside
    /// the capped `snapshots` window from one deleted repository-side, and keep
    /// absence expiry on for repositories larger than the window. `None` when
    /// the catalog wasn't scanned, the listing exceeded the digest's ceiling
    /// ([`crate::digest::DIGEST_WIDTHS`]), or the mover predates the field —
    /// the controller then treats a truncated result as membership-unknown.
    /// Never trimmed by [`enforce_result_size_budget`]: it reserves its budget.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub listed_ids: Option<crate::digest::ListedIds>,
    /// Logical bytes under management over the FULL post-prefilter listing
    /// (the newest snapshot's size per source), so `storageStats.totalSizeBytes`
    /// does not under-count sources outside the capped window. `None` when the
    /// catalog wasn't scanned or the mover predates the field; the controller
    /// then falls back to computing it from `snapshots`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub logical_bytes: Option<i64>,
    /// Count of content-index blobs (`kopia index list`), when it could be read.
    /// Best-effort: `None` if the query failed (the controller then leaves the
    /// prior `status.storageStats.indexBlobCount` untouched). The controller
    /// warns when this crosses `spec.health.indexBlobWarnThreshold`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub index_blob_count: Option<i64>,
    /// The epoch parameters the repository reports (`repository status`), for the
    /// controller to mirror into `status.parameters.epoch` (#258). Best-effort: `None` when
    /// the status could not be read or the format predates epoch indexes. This is what
    /// makes the set-parameters apply honest — it is deliberately non-fatal, so a failed
    /// apply must remain VISIBLE as drift from `spec` rather than silently doing nothing.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub epoch: Option<kopiur_api::repository::ObservedEpochParameters>,
    /// Why `kopia repository set-parameters` did not apply, when it was asked to and
    /// failed (#258). `None` means "nothing to do, or it worked".
    ///
    /// The apply is deliberately best-effort — a bad parameter must not take an otherwise
    /// healthy repository to `Failed`, matching the maintenance-owner restamp a few lines
    /// above it. But best-effort must not mean SILENT: without this the only trace is a
    /// mover log line nobody reads and a `status.parameters.epoch` that quietly disagrees
    /// with `spec`. The controller turns this into a Warning event on the repository.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub epoch_error: Option<String>,
    /// The blob retention the repository reports (`repository status`), for the controller
    /// to mirror into `status.parameters.blobRetention` (#332). Same best-effort contract as
    /// `epoch`: `None` when the status could not be read.
    ///
    /// There is deliberately no `blob_retention_error` sibling — epoch tuning and blob
    /// retention are applied by ONE `set-parameters` command, so they fail together and
    /// `epoch_error` carries the single reason.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub blob_retention: Option<kopiur_api::repository::ObservedBlobRetention>,
    /// What `spec.seed` did on this run (issue #380), or `None` when the work
    /// spec armed no seed. On a seed-armed run this doubles as the controller's
    /// **mover-skew acknowledgment**: a success WITHOUT it means an older mover
    /// image dropped the unknown `seed` field and initialized an empty
    /// repository instead — see [`SeedOutcome`].
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub seed: Option<SeedOutcome>,
    /// Structured failure block on `success == false`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub failure: Option<FailureBlock>,
}

impl BootstrapResult {
    /// A successful bootstrap outcome. `snapshot_count: None` = the catalog
    /// listing did not run (a `probe_only` bootstrap).
    pub fn ready(
        created: bool,
        unique_id: Option<String>,
        snapshot_count: Option<i64>,
        snapshots: Vec<SnapshotListEntry>,
        snapshots_truncated: bool,
        foreign_suffix_dropped: i64,
        index_blob_count: Option<i64>,
    ) -> Self {
        BootstrapResult {
            success: true,
            created,
            unique_id,
            snapshot_count,
            snapshots,
            snapshots_truncated,
            foreign_suffix_dropped,
            listed_ids: None,
            logical_bytes: None,
            index_blob_count,
            epoch: None,
            epoch_error: None,
            blob_retention: None,
            seed: None,
            failure: None,
        }
    }

    /// Attach the epoch parameters observed at the end of the bootstrap. Separate from
    /// [`BootstrapResult::ready`] rather than an eighth positional argument to it — the
    /// call site is already at the limit of what a positional list can carry legibly.
    pub fn with_epoch(
        mut self,
        epoch: Option<kopiur_api::repository::ObservedEpochParameters>,
        epoch_error: Option<String>,
    ) -> Self {
        self.epoch = epoch;
        self.epoch_error = epoch_error;
        self
    }

    /// Attach the catalog membership digest and full-listing logical bytes
    /// (issue #476). A sibling of [`BootstrapResult::with_epoch`] for the same
    /// reason: the positional list of [`BootstrapResult::ready`] is full.
    pub fn with_catalog_membership(
        mut self,
        listed_ids: Option<crate::digest::ListedIds>,
        logical_bytes: Option<i64>,
    ) -> Self {
        self.listed_ids = listed_ids;
        self.logical_bytes = logical_bytes;
        self
    }

    /// Attach the blob retention observed at the end of the bootstrap (#332). A sibling of
    /// [`BootstrapResult::with_epoch`] rather than two more positional arguments to it, for
    /// the same reason that one exists.
    pub fn with_blob_retention(
        mut self,
        blob_retention: Option<kopiur_api::repository::ObservedBlobRetention>,
    ) -> Self {
        self.blob_retention = blob_retention;
        self
    }

    /// A terminal-failure outcome carrying the kopia error class + stderr tail.
    pub fn failed(err: &KopiaError) -> Self {
        BootstrapResult::with_failure(failure_block_from_kopia(err))
    }

    /// A terminal-failure outcome carrying a typed [`crate::error::MoverError`].
    ///
    /// The sibling of [`Self::failed`] for the bootstrap failures that are NOT
    /// kopia invocations — a seed whose source credentials could not be staged,
    /// or whose source password env is unset. Class, retry hint and message all
    /// come from the error itself (`From<&MoverError> for FailureBlock`), so
    /// they cannot drift from each other.
    pub fn from_mover_error(err: &crate::error::MoverError) -> Self {
        BootstrapResult::with_failure(FailureBlock::from(err))
    }

    /// The one place a FAILED [`BootstrapResult`] is built. Every failure
    /// constructor funnels through it so a new one cannot forget a field — and
    /// so the "a failed run reports no seed outcome" rule below has a single
    /// site rather than one copy per class.
    fn with_failure(failure: FailureBlock) -> Self {
        BootstrapResult {
            success: false,
            created: false,
            unique_id: None,
            snapshot_count: None,
            snapshots: Vec::new(),
            snapshots_truncated: false,
            foreign_suffix_dropped: 0,
            listed_ids: None,
            logical_bytes: None,
            index_blob_count: None,
            epoch: None,
            epoch_error: None,
            blob_retention: None,
            // A FAILED seed carries no outcome: the mover-skew guard only needs
            // an acknowledgment on the SUCCESS path (a failure already stops the
            // controller from reporting a Ready — and empty — repository), and a
            // half-populated outcome would read as a seed that partly worked.
            seed: None,
            failure: Some(failure),
        }
    }

    /// A terminal-failure outcome for "connect found no repository and
    /// `spec.create.enabled` is false". Unlike [`BootstrapResult::failed`] (which
    /// relays a kopia error class), this carries the
    /// [`REPOSITORY_NOT_INITIALIZED_CLASS`] sentinel + a fixed actionable message so
    /// the controller renders a dedicated `RepositoryNotInitialized` reason telling
    /// the operator to enable create — not a bare, confusing `NotFound`. Never
    /// retryable: it needs a spec change.
    pub fn not_initialized() -> Self {
        BootstrapResult::sentinel(
            REPOSITORY_NOT_INITIALIZED_CLASS,
            REPOSITORY_NOT_INITIALIZED_MESSAGE.to_string(),
            false,
        )
    }

    /// A terminal-failure outcome for "connect found no repository and this
    /// object was once `Ready`" ([`REPOSITORY_REINITIALIZE_BLOCKED_CLASS`], issue
    /// #435). Never retryable: nothing at the backend will change on its own, and
    /// the only ways out are a human ack or a restored backend — both of which
    /// re-trigger the reconciler.
    ///
    /// `message` must come from [`reinitialize_blocked_message`] so the Job path
    /// and the controller's in-process path stay byte-identical.
    pub fn reinitialize_blocked(message: String) -> Self {
        BootstrapResult::sentinel(REPOSITORY_REINITIALIZE_BLOCKED_CLASS, message, false)
    }

    /// A terminal-failure outcome for a KOPIUR-decided (non-kopia) bootstrap
    /// verdict: a fixed sentinel `class` plus an actionable `message` the
    /// controller renders verbatim as a condition. `retry_recommended` says
    /// whether re-running the same pod could succeed without a spec change.
    ///
    /// One constructor for all of them so a new sentinel cannot forget a field
    /// (every seed failure class and [`Self::not_initialized`] go through it).
    fn sentinel(class: &str, message: String, retry_recommended: bool) -> Self {
        BootstrapResult::with_failure(FailureBlock {
            kopia_error_class: class.to_string(),
            message,
            stderr_tail: None,
            exit_code: None,
            retry_recommended,
            // A synthesized outcome, not a kopia invocation failure — the call
            // itself succeeded in reporting the state we refuse.
            op: None,
        })
    }

    /// A terminal-failure outcome for a broken internal invariant
    /// ([`BOOTSTRAP_INTERNAL_INCONSISTENCY_CLASS`]). `detail` names the
    /// contradiction; it is a fixed, per-call-site string, never a per-attempt
    /// value, because the controller renders the message verbatim as a
    /// condition.
    pub fn internal_inconsistency(detail: &str) -> Self {
        BootstrapResult::sentinel(
            BOOTSTRAP_INTERNAL_INCONSISTENCY_CLASS,
            format!(
                "{detail}. This is a kopiur bug, not a repository problem, and retrying will \
                 not help. Fix: report it with the bootstrap Job's pod logs and the \
                 repository's spec"
            ),
            false,
        )
    }

    /// A terminal-failure outcome for "`spec.seed`'s source backend answered but
    /// holds no kopia repository" ([`SEED_SOURCE_NOT_FOUND_CLASS`]). Retryable:
    /// the source may simply not exist YET (a replication that has not run), and
    /// the controller's recycle arm relaunches the bootstrap every ~2 minutes —
    /// which is the promptness disaster recovery wants.
    pub fn seed_source_not_found() -> Self {
        BootstrapResult::sentinel(
            SEED_SOURCE_NOT_FOUND_CLASS,
            SEED_SOURCE_NOT_FOUND_MESSAGE.to_string(),
            true,
        )
    }

    /// A terminal-failure outcome for "`spec.seed`'s source holds zero snapshots
    /// and `allowEmptySource` is false" ([`SEED_SOURCE_EMPTY_CLASS`]). Retryable
    /// for the same reason as [`Self::seed_source_not_found`]: a mirror that
    /// fills up later seeds on the next pass with no further action.
    pub fn seed_source_empty() -> Self {
        BootstrapResult::sentinel(
            SEED_SOURCE_EMPTY_CLASS,
            SEED_SOURCE_EMPTY_MESSAGE.to_string(),
            true,
        )
    }

    /// A terminal-failure outcome for "a seed was armed but this repository is
    /// initialized and empty" ([`SEED_LEFT_EMPTY_CLASS`]). Retryable **under the
    /// resume contract** — see that constant.
    pub fn seed_left_empty() -> Self {
        BootstrapResult::sentinel(
            SEED_LEFT_EMPTY_CLASS,
            SEED_LEFT_EMPTY_MESSAGE.to_string(),
            true,
        )
    }

    /// A terminal-failure outcome for a migrate-mode seed whose post-verify
    /// found snapshots missing at the destination ([`SEED_INCOMPLETE_CLASS`]).
    ///
    /// Unlike its two siblings the message interpolates counts and a bounded
    /// sample, because *which* snapshots did not arrive is the whole diagnostic
    /// — and unlike a per-attempt temp filename, those values are stable
    /// properties of the copy rather than of the pod.
    pub fn seed_incomplete(missing: usize, expected: usize, sample: &str) -> Self {
        BootstrapResult::sentinel(
            SEED_INCOMPLETE_CLASS,
            format!(
                "seeding is incomplete: {missing} of {expected} snapshot(s) did not arrive \
                 (kopia's per-source errors are in the bootstrap Job's pod logs). Missing (up \
                 to {cap} shown): {sample}. Retried automatically; only missing snapshots are \
                 copied. If it never converges, check the source with `kopia snapshot verify`",
                cap = crate::error::MISSING_SAMPLE_CAP
            ),
            true,
        )
    }

    /// Attach the [`SeedOutcome`] for a seed-armed run. Separate from
    /// [`BootstrapResult::ready`] for the same reason
    /// [`BootstrapResult::with_epoch`] is: the positional list is already at the
    /// limit of what stays legible.
    ///
    /// MUST be called on every seed-armed success — including the
    /// already-initialized no-op — or the controller treats the result as
    /// written by a mover too old to understand `spec.seed` (see [`SeedOutcome`]).
    pub fn with_seed(mut self, seed: Option<SeedOutcome>) -> Self {
        self.seed = seed;
        self
    }
}

/// Whether, after a failed connect, the mover should attempt `repository
/// create`. Pure so it is unit-tested without kopia.
///
/// `uninitialized` is kopia's "repository not initialized" proof on the connect's
/// stderr ([`kopiur_kopia::notfound_is_uninitialized`]); it gates ONLY the
/// [`CreateGrant::ReinitAck`] arm and is ignored for [`CreateGrant::Enabled`].
///
/// Create is attempted only when the grant permits it AND the failure class does
/// not indicate an *existing* repository or a problem that `create` cannot fix:
/// - `AuthFailure` ⇒ a repo exists here that the password can't open — never
///   recreate (would risk a second repo / mask the real wrong-password error).
/// - `Locked` ⇒ a repo exists and is held by another writer — retry, don't create.
/// - `AccessDenied` ⇒ the backend denied access (bad creds, or the bucket/path
///   doesn't exist) — `create` would be denied too; don't mask it, surface the fix.
/// - `PermissionDenied` ⇒ the repo path isn't writable by our UID — `create`
///   would also fail with EACCES; surface the ownership/mode fix instead.
/// - everything else (`NotFound`, `RepositoryUnavailable`, `SourceError`,
///   `Unknown`) ⇒ attempt create. kopia's own `create` refuses to overwrite an
///   existing repository (the format blob backstop), so this can never smash
///   data; a genuinely unreachable backend simply fails `create` too, surfacing
///   the real error.
///
/// ```
/// use kopiur_kopia::KopiaErrorClass;
/// use kopiur_mover::bootstrap::{CreateGrant, should_attempt_create};
///
/// // Repo absent (or some other unclassified miss) + auto-create ⇒ create it.
/// assert!(should_attempt_create(CreateGrant::Enabled, KopiaErrorClass::NotFound, false));
/// // An existing repo we can't open (wrong password) must never be recreated.
/// assert!(!should_attempt_create(CreateGrant::Enabled, KopiaErrorClass::AuthFailure, false));
/// // auto-create off ⇒ never create, whatever the class.
/// assert!(!should_attempt_create(CreateGrant::Denied, KopiaErrorClass::NotFound, false));
/// // An acked re-initialize needs the backend to have PROVED empty.
/// assert!(should_attempt_create(CreateGrant::ReinitAck, KopiaErrorClass::NotFound, true));
/// assert!(!should_attempt_create(CreateGrant::ReinitAck, KopiaErrorClass::NotFound, false));
/// ```
pub fn should_attempt_create(
    grant: CreateGrant,
    class: KopiaErrorClass,
    uninitialized: bool,
) -> bool {
    // Delegates rather than restating the gate: [`bootstrap_init_action`] is the
    // single decision, and this is its `Create` arm. `seed_armed: false` (no
    // seed is in play on this call, so `resume` is moot too). `Some(class)`
    // because a create decision only arises from a FAILED connect.
    matches!(
        bootstrap_init_action(false, false, grant, Some(class), uninitialized),
        BootstrapInitAction::Create
    )
}

#[cfg(test)]
mod tests;
