//! Deterministic, bounded name construction shared by the reconcilers.
//!
//! Kubernetes object names generated from user-chosen CR names must be (a)
//! **stable** — identical across reconciles, controller restarts, and HA
//! replicas, so re-applies converge instead of leaking a renamed sibling —
//! and (b) **bounded** — a Job name must fit the 63-char DNS-label limit (and
//! leave headroom when it is re-embedded in labels/pod names). Both helpers
//! hash with FNV-1a, chosen over `std`'s `DefaultHasher` because the latter
//! (SipHash) is explicitly not guaranteed stable across Rust releases — a
//! toolchain upgrade must never rename cluster objects.

use kopiur_api::common::{RepositoryKind, RepositoryRef};

/// [`capped_name`] (63-char DNS-label cap: 46-char prefix + 16-hex FNV-1a),
/// [`short_hash`] (8 hex) and [`wide_hash`] (16 hex) live in
/// [`kopiur_api::naming`] so the controller, mover, ops and api schemes share one
/// hash; re-exported here so existing `crate::naming::*` paths keep working.
/// `capped_name` also names Secrets and adopted `Snapshot` CRs: changing it would
/// rename live objects.
pub use kopiur_api::naming::{capped_name, short_hash, wide_hash};

/// A Job looked up by name, under its bounded `current` name, and — when it
/// differs and could have been created — its pre-cap `legacy` name
/// ([`legacy_job_name`]): `(capped_job_name(full), legacy)`. The ONE derivation
/// behind every "find an in-flight Job under its old name before creating the
/// new one" upgrade path (pin, discovery, restore); `io::job_name_in_use`
/// resolves which of the two is live.
pub fn job_names(full: &str) -> (String, Option<String>) {
    let current = capped_job_name(full);
    let legacy = legacy_job_name(full, &current);
    (current, legacy)
}

/// Cap a generated **Job** name at [`kopiur_api::consts::JOB_NAME_MAX`] (57) so the
/// `<job>-pgt-0` pod-group template Kubernetes 1.37's `WorkloadWithJob` derives
/// from it is still a valid 63-character name (#547). Short names pass through
/// unchanged; longer ones keep their leading 40 characters plus a stable FNV-1a
/// hash of the full name (16 hex), so they stay unique and deterministic.
///
/// A separate helper on purpose: [`capped_name`] (63) also names Secrets and
/// adopted `Snapshot` CRs, and changing it would rename live objects. A caller
/// switching a Job from `capped_name` to this must keep finding an in-flight Job
/// under its old name (see [`legacy_job_name`]) unless the name is never a lookup
/// key.
pub fn capped_job_name(full: &str) -> String {
    kopiur_api::naming::capped_with_wide_hash(full, kopiur_api::consts::JOB_NAME_MAX, &['-', '.'])
}

/// Deterministic, ≤52-byte, DNS-1123-safe slot/run Job name: `<stem><suffix>`,
/// or — when that would overflow — the stem truncated with `-<short_hash(stem)>`
/// before the WHOLE `suffix` (so truncation never merges two slots or modes).
///
/// The cap is **52, not 63**: the other 11 bytes of the 63-byte `job-name` label
/// budget are reserved for the `-<5-char>` pod-name suffix the Job controller
/// appends. The one home for the replication (`-repl-`/`-srepl-`/manual),
/// maintenance (`-q-`/`-f-`/`-mq-`/`-mf-`) and verify (`-vfy-…`) names — these
/// are LOOKUP KEYS for in-flight Jobs, so the output must never change.
pub fn suffixed_job_name(stem: &str, suffix: &str) -> String {
    const SLOT_JOB_NAME_MAX: usize = 52;
    kopiur_api::naming::bounded_name(stem, suffix, SLOT_JOB_NAME_MAX)
}

/// The name a Job that is looked up by name had under the previous scheme, when
/// it differs from the `current` one: `Some(legacy)` means "check for an
/// in-flight Job called `legacy` before creating `current`" (#547 upgrade path).
/// `None` when the two agree (every name ≤ 57 characters), so the common case
/// costs no extra GET. A legacy name over 63 characters could never have been
/// created (Kubernetes rejects it), so it is not worth a lookup either.
pub fn legacy_job_name(legacy: &str, current: &str) -> Option<String> {
    (legacy != current && legacy.len() <= 63).then(|| legacy.to_string())
}

/// The stable 6-hex per-repository tag used by multi-repo verify Job names
/// (`<policy>-vfy-<q|d>-<r6>-<unix>`) and the [`crate::consts::VERIFY_REPO_LABEL`]
/// value: [`short_hash`] over the normalized repo key
/// ([`kopiur_api::common::repo_key`]), truncated to 6. Six hex disambiguates a
/// policy's ≤8 repositories with room to spare (same budget reasoning as
/// `kopiur_api::expand::cache_pvc_name`'s h6) while keeping the Job-name slug
/// legible; label-safe where the raw `Kind/ns/name` key is not.
pub fn repo_tag6(repo_key: &str) -> String {
    short_hash(repo_key).chars().take(6).collect()
}

/// Stable per-repo key from a **normalized/pinned** [`RepositoryRef`]:
/// `"repository:{ns}/{name}"` for a namespaced `Repository`,
/// `"clusterrepository:{name}"` for a `ClusterRepository`. Distinguishes two
/// `Repository`s of the same name in different namespaces, and a `Repository`
/// from a `ClusterRepository` of the same name.
///
/// **Named `pinned_repo_key`, not `repo_key`, on purpose.**
/// [`kopiur_api::common::repo_key`] is a DIFFERENT function with a different
/// normalization (`"Repository/{ns}/{name}"`, and it takes the owning
/// namespace as a second argument so it can normalize an unpinned ref itself).
/// This one takes the ref alone and therefore requires the caller to have
/// normalized already — pass a ref that has been through
/// [`kopiur_api::common::normalized_repository_ref`] (equivalently
/// `crate::snapshot::pinned_repository_ref`), or a `Repository` ref with an
/// absent namespace degrades to the key `repository:/{name}`, which silently
/// SPLITS a repository's pool/batch into two. The two spellings sitting in one
/// crate under one name was the footgun; the rename is the fix.
///
/// An unpinned ref still degrades gracefully rather than panicking — the batch
/// path's counting set deliberately relies on that (over-count is fail-safe).
pub fn pinned_repo_key(r: &RepositoryRef) -> String {
    match r.kind {
        RepositoryKind::Repository => format!(
            "repository:{}/{}",
            r.namespace.as_deref().unwrap_or_default(),
            r.name
        ),
        RepositoryKind::ClusterRepository => format!("clusterrepository:{}", r.name),
    }
}

/// Label-value-safe short form of [`pinned_repo_key`] for Job labels:
/// Kubernetes label values forbid `:`/`/`, so this hashes the key rather than
/// embedding it verbatim. `<=40-char name prefix>-<hash8>`, always well under
/// the 63-char label-value limit.
///
/// Two Job labels carry this value and both are load-bearing selectors:
/// [`crate::consts::DELETE_REPO_LABEL`] (batch-delete single-flight) and
/// [`kopiur_api::consts::REPO_POOL_LABEL`] (per-repository mover concurrency).
/// Both count "the runs belonging to ONE repository", so the input ref must be
/// normalized — see [`pinned_repo_key`].
pub fn repo_label(r: &RepositoryRef) -> String {
    let short: String = r.name.chars().take(40).collect();
    let hash = short_hash(&pinned_repo_key(r));
    format!("{short}-{hash}")
}

/// The dedicated persistent kopia-cache PVC for ONE repository's batch
/// snapshot-delete (`snapdel-*`) Jobs (#582): `kopiur-cache-snapdel-<repo_label>`.
///
/// Keyed by [`repo_label`] (so a namespaced `Repository` and a `ClusterRepository`
/// of the same name, or two same-named repositories in different namespaces, never
/// share a cache) and capped by [`capped_name`]. `repo_label` keeps up to 40 chars
/// of the repository name, which may contain `.`; that is mapped to `-` so the
/// result is a single DNS-1123 label (a `.-` sequence would be an invalid
/// subdomain). Needs a NORMALIZED ref, like `repo_label`.
pub fn snapdel_cache_pvc_name(r: &RepositoryRef) -> String {
    let label = repo_label(r).replace('.', "-").to_ascii_lowercase();
    capped_name(&format!("kopiur-cache-snapdel-{label}"))
}

#[cfg(test)]
mod tests;

/// The bootstrap/catalog-scan ("discovery") Job name for a repository of either
/// kind.
///
/// "discovery", not "bootstrap": the FIRST run does bootstrap the repository,
/// but every later run of this Job is a catalog re-scan — the name follows the
/// recurring purpose users actually see. (`{repo}-bootstrap` is the pre-rename
/// name, still reaped by `io::legacy_bootstrap_cleared` during an upgrade.)
///
/// Shared because the name is a LOOKUP KEY in four places across the two
/// repository reconcilers — the launch, the finished-Job read, the recycle, and
/// the `ClusterRepository` deletion path that reaps an in-flight seeding Job
/// (#380). A typo in any one of them silently means "no Job here": the
/// reconciler would launch a second mover against the same repository, or leave
/// a 24h seeding Job running after its CR is gone.
///
/// Capped to [`kopiur_api::consts::JOB_NAME_MAX`] (#547), so a repository name
/// of 48+ characters gets a hashed name. The pre-#547 uncapped name of an
/// in-flight Job is [`legacy_discovery_job_name`]; callers resolve which one is
/// live with `io::discovery_job_name_in_use` so an upgrade mid-run never launches
/// a second mover against the repository.
///
/// ```
/// assert_eq!(kopiur_controller::naming::discovery_job_name("nas"), "nas-discovery");
/// ```
pub fn discovery_job_name(repo: &str) -> String {
    capped_job_name(&format!("{repo}-discovery"))
}

/// The pre-#547 uncapped discovery Job name, when it differs from
/// [`discovery_job_name`] and could have been created (≤ 63 characters):
/// `Some` only for repository names of 48 to 53 characters.
pub fn legacy_discovery_job_name(repo: &str) -> Option<String> {
    discovery_job_names(repo).1
}

/// [`job_names`] of the discovery Job: `(discovery_job_name(repo),
/// legacy_discovery_job_name(repo))`, derived once.
pub fn discovery_job_names(repo: &str) -> (String, Option<String>) {
    job_names(&format!("{repo}-discovery"))
}

#[cfg(test)]
mod discovery_job_name_tests;

/// The direct `Restore`'s mover Job name, and the name the same Job had before
/// #887 when that differs and could have been created.
///
/// The Job used to be named after the Restore itself, unbounded, so a Restore
/// name over 63 characters (the CLI's default `restore-<source>-<ts>` for a
/// replicated snapshot) produced a Job the apiserver rejected. `current` is
/// [`capped_job_name`] of the Restore name — the identity up to 57 characters,
/// so nearly every Restore keeps its historic Job name. `legacy` is `Some` only
/// for Restore names of 58 to 63 characters, whose uncapped Job was valid and
/// may be in flight across the upgrade: callers look it up FIRST and adopt it,
/// so an upgrade never launches a second mover into the same target. Mirrors
/// `snapshot::pin_jobs::pin_job_names`.
///
/// The ConfigMap work spec and the mover's job-name label follow `current`
/// (they are named after the Job), so they are bounded too.
pub fn restore_job_names(restore: &str) -> (String, Option<String>) {
    job_names(restore)
}

#[cfg(test)]
mod restore_job_name_tests;
