//! The stable per-CR projected credential copy: its name ([`CredsPrefix`]),
//! its body ([`build_projected_secret`]), and whose it is ([`projected_ownership`]).

use super::*;

use std::collections::BTreeMap;

use k8s_openapi::apimachinery::pkg::apis::meta::v1::OwnerReference;
use kube::core::ObjectMeta;

use crate::consts::PROJECTED_FROM_ANNOTATION;

/// Stable, per-CR prefix for projected credential Secret names
/// (`{prefix}-creds-{idx}`).
///
/// Deliberately NOT constructible from an arbitrary string: every constructor
/// takes only the consuming CR's name, so a per-run (slot-timestamped) mover
/// Job name can never reach a Secret name again. Pre-#231 versions named copies
/// after the Job, so every recurring run of a *long-lived* CR (Maintenance,
/// verification) minted a NEW Secret with no delete path — unbounded
/// accumulation of live credential copies, the sibling of the per-run work-spec
/// ConfigMap leak (#224). With a stable name the force-SSA
/// [`super::apply`](fn@crate::io::apply) refreshes ONE object per (CR, source) in
/// place. The kind slug keeps two CR kinds sharing a name (Snapshot `db` + Restore
/// `db`) from fighting over one Secret; the residual user-crafted collision (a
/// Snapshot literally named `db-restore`) is caught by the [`projected_ownership`]
/// guard as an actionable error.
///
/// **A stable name bounds the copy count per CR — NOT per run.** [`Self::snapshot_backup`]
/// keys on a `Snapshot`, which is *itself* the per-run object, so "one copy per CR"
/// is still one copy per backup: the same leak, entering through the front door
/// (#240). Do not read the ownerRef as the lifetime. A copy lives only while some
/// mover Job can still load it via `envFrom`; past that it is reaped at the
/// consuming CR's terminal arm, with [`crate::sweep`] as the backstop.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CredsPrefix(String);

impl CredsPrefix {
    /// Backup mover of a `Snapshot` — bare CR name, keeping the pre-#231
    /// on-cluster Secret name (`{cr}-creds-{idx}`) on the common path.
    ///
    /// The `Snapshot` is per-run, so unlike every other constructor here this one
    /// yields a per-run Secret name. #234 renamed nothing on this path and the leak
    /// survived it; the fix is lifetime, not naming (see the type's docs).
    pub fn snapshot_backup(cr: &str) -> Self {
        Self(cr.to_string())
    }
    /// A browse session Job (`kopiur_ops`), named after the Job itself: the Job
    /// asks for `kopiur_api::creds::browse_session_copy_name` before the copy
    /// exists, and a session Job name is short enough that capping never
    /// changes it, so both sides land on the same name.
    pub fn browse_session(job: &str) -> Self {
        Self(job.to_string())
    }
    /// Restore mover of a `Restore` (its populate stage shares the copy).
    pub fn restore(cr: &str) -> Self {
        Self(format!("{cr}-restore"))
    }
    /// Pin/unpin mover of a `Snapshot`.
    pub fn snapshot_pin(cr: &str) -> Self {
        Self(format!("{cr}-pin"))
    }
    /// Per-repository BATCH deletion mover (mass-deletion protection). Named after
    /// the batch Job, not any one member: the batch runs at the repository's home
    /// namespace with projection HARDCODED OFF, so no per-CR credential copy is
    /// ever minted — this prefix only names/reaps a hypothetical leftover.
    pub fn snapshot_delete_batch(job: &str) -> Self {
        Self(job.to_string())
    }
    /// Maintenance mover of a `Maintenance` CR. Shared by cron quick/full and
    /// manual runs: the per-CR single-flight gate means no concurrent writers,
    /// and every mode resolves the same source Secrets.
    pub fn maintenance(cr: &str) -> Self {
        Self(format!("{cr}-maint"))
    }
    /// Verification mover of a `SnapshotPolicy` (both tiers; single-flight).
    pub fn verification(policy: &str) -> Self {
        Self(format!("{policy}-vfy"))
    }
    /// Per-repository verify mover of a MULTI-repo `SnapshotPolicy` (#368):
    /// `{policy}-vfy-{r6}` with `r6` = [`crate::naming::repo_tag6`] over the
    /// normalized repo key, so the N concurrent per-repo verifies never share
    /// a projected-Secret name for different repositories. The single-repo
    /// shape keeps [`Self::verification`]'s byte-identical prefix.
    pub fn verification_for_repo(policy: &str, repo6: &str) -> Self {
        Self(format!("{policy}-vfy-{repo6}"))
    }
    /// Replication mover of a `RepositoryReplication` (never projects today;
    /// the slug exists so a future opt-in cannot collide — the cleanup GETs
    /// under this prefix are guaranteed misses, an accepted per-run cost).
    pub fn replication(cr: &str) -> Self {
        Self(format!("{cr}-repl"))
    }
    /// Bootstrap mover of a `Repository` (never projects; same-namespace).
    pub fn bootstrap(repo: &str) -> Self {
        Self(format!("{repo}-bootstrap"))
    }
    /// SEED-SOURCE credentials of a seeding bootstrap mover (issue #380). One
    /// bootstrap pod touches TWO repositories in migrate mode — this one and
    /// the source it copies from — so the source side gets its own stable
    /// prefix, DISTINCT from [`Self::bootstrap`]: a shared prefix would make
    /// the source projection clobber this repository's own `-creds-0` copy.
    pub fn seed(repo: &str) -> Self {
        Self(format!("{repo}-seed"))
    }
    /// SOURCE-side credentials of a `SnapshotReplication`'s mover (issue #368).
    /// One mover pod touches TWO repository CRs, each with its own credential
    /// Secrets, so the two sides get DISTINCT stable prefixes — a shared prefix
    /// would make the second projection clobber the first's `-creds-0` copy.
    pub fn snapshot_replication_src(cr: &str) -> Self {
        Self(format!("{cr}-srepl-src"))
    }
    /// DESTINATION-side credentials of a `SnapshotReplication`'s mover (the
    /// `KOPIUR_DEST_`-prefixed envFrom side). See
    /// [`Self::snapshot_replication_src`].
    pub fn snapshot_replication_dst(cr: &str) -> Self {
        Self(format!("{cr}-srepl-dst"))
    }

    /// The projected copy's Secret name for the `idx`-th credential source,
    /// capped to a valid DNS label (long CR names truncate + hash over the
    /// FULL name, so per-idx names stay distinct and deterministic).
    pub fn secret_name(&self, idx: usize) -> String {
        crate::naming::capped_name(&format!("{}-creds-{idx}", self.0))
    }
}

/// Build a kopiur-managed copy of a source credential `Secret` for `job_ns`,
/// owned by the consuming CR (`owner`) — the owner and the copy are always in the
/// same namespace, so the ownerRef is valid (cross-namespace ownerRefs are
/// forbidden by Kubernetes, and would never GC). Pure (no IO) so the shape is
/// unit-testable; `now` is the injected clock. Copies `data`/`stringData`
/// verbatim and preserves the source `type`; records the source in
/// [`PROJECTED_FROM_ANNOTATION`] and marks the copy stable-per-CR via
/// [`crate::consts::CREDS_SCOPE_LABEL`] (its absence is how the sweep recognizes
/// legacy per-run copies). Not marked immutable — it is re-applied (refreshed
/// from source) on every run.
///
/// The ownerRef alone does NOT bound the copy's life: a `Snapshot` is a *per-run*
/// CR that outlives its mover Job by the whole retention window, so a copy owned
/// by one sits in the workload namespace holding live repository credentials long
/// after anything could read it. The copy's real lifetime is "while a mover Job can
/// still load it via `envFrom`" — enforced by the terminal-arm reap and the sweep,
/// with [`crate::consts::PROJECTED_AT_ANNOTATION`] as the freshness clock and the
/// guarantee that a re-projection is a real write (see that const's docs).
pub fn build_projected_secret(
    name: &str,
    job_ns: &str,
    owner: OwnerReference,
    src: &Secret,
    now: chrono::DateTime<chrono::Utc>,
) -> Secret {
    let src_ns = src.metadata.namespace.clone().unwrap_or_default();
    let src_name = src.metadata.name.clone().unwrap_or_default();
    let labels = crate::io::finalizer::child_labels(&[
        (
            crate::consts::COMPONENT_LABEL,
            crate::consts::CREDS_COMPONENT,
        ),
        (
            crate::consts::CREDS_SCOPE_LABEL,
            crate::consts::CREDS_SCOPE_CR,
        ),
    ]);
    let annotations = BTreeMap::from([
        (
            PROJECTED_FROM_ANNOTATION.to_string(),
            format!("{src_ns}/{src_name}"),
        ),
        (
            crate::consts::PROJECTED_AT_ANNOTATION.to_string(),
            now.to_rfc3339(),
        ),
    ]);
    Secret {
        metadata: ObjectMeta {
            name: Some(name.to_string()),
            namespace: Some(job_ns.to_string()),
            labels: Some(labels),
            annotations: Some(annotations),
            owner_references: Some(vec![owner]),
            ..Default::default()
        },
        data: src.data.clone(),
        string_data: src.string_data.clone(),
        type_: src.type_.clone().or_else(|| Some("Opaque".to_string())),
        immutable: None,
    }
}

/// Who holds a would-be projection target name (the stable-name collision
/// guard). Pure + exhaustive so the fail-closed decision is unit-tested.
#[derive(Debug)]
pub enum ProjectedOwnership<'a> {
    /// No Secret of that name exists — free to apply.
    Free,
    /// Exists and its controller ownerRef uid matches the consuming CR — ours
    /// to refresh.
    OwnedBySelf,
    /// Exists but is controlled by a different owner (`Some`) or carries no
    /// controller ownerRef at all (`None`, e.g. a user-created Secret). Never
    /// overwrite: force-SSA would silently flip the ownerRef and data.
    OwnedByOther(Option<&'a OwnerReference>),
}

/// Classify an existing Secret at a projection target name against the
/// consuming CR's uid. `None` (not found) is `Free` — a recreated same-name CR
/// (new uid) must pass once GC reaped the old copy.
///
/// Takes the Secret's **metadata** only (#382 M2b): every input this decision
/// needs (the controller ownerRef) lives there, so callers holding either a
/// full `Secret` or a metadata-only `PartialObjectMeta<Secret>` read share it.
pub fn projected_ownership<'a>(
    existing: Option<&'a ObjectMeta>,
    owner_uid: &str,
) -> ProjectedOwnership<'a> {
    let Some(meta) = existing else {
        return ProjectedOwnership::Free;
    };
    let controller = meta
        .owner_references
        .as_deref()
        .unwrap_or_default()
        .iter()
        .find(|r| r.controller == Some(true));
    match controller {
        Some(r) if r.uid == owner_uid => ProjectedOwnership::OwnedBySelf,
        other => ProjectedOwnership::OwnedByOther(other),
    }
}

/// Actionable message when the stable projection name is already held by a
/// different owner (two CRs whose names collide under the `-creds-` scheme,
/// e.g. a Snapshot literally named `db-restore` next to a Restore `db`).
/// The what/why/fix rule.
pub(super) fn projection_name_conflict_message(
    proj_name: &str,
    job_ns: &str,
    existing: Option<&OwnerReference>,
    ctx: &CredsContext,
) -> String {
    let holder = match existing {
        Some(r) => format!("it is controlled by {} `{}`", r.kind, r.name),
        None => "it is not managed by kopiur (likely user-created)".to_string(),
    };
    format!(
        "credential projection blocked for {kind} `{name}`: Secret `{proj_name}` in namespace \
         `{job_ns}` already exists and {holder}. Fix: rename one of the colliding resources, or \
         delete the Secret if it is stale.",
        kind = ctx.repo_kind,
        name = ctx.repo_name,
    )
}

/// Whether a Secret is a stable per-CR projected copy owned by `owner_uid` —
/// the fail-closed gate for every resolve-path delete (index shrink, disabled
/// projection). Requires BOTH the [`crate::consts::CREDS_SCOPE_LABEL`] marker
/// (legacy per-run copies belong to the sweep, user Secrets to the user) AND a
/// matching controller ownerRef. Pure so it is unit-tested. Metadata-typed
/// (#382 M2b): labels + ownerRefs are all it reads, so the reap pre-check can
/// feed it from a metadata-only GET and the Secret payload never crosses the
/// wire.
pub fn is_reapable_projected_copy(meta: &ObjectMeta, owner_uid: &str) -> bool {
    let marked = meta.labels.as_ref().is_some_and(|l| {
        l.get(crate::consts::CREDS_SCOPE_LABEL).map(String::as_str)
            == Some(crate::consts::CREDS_SCOPE_CR)
    });
    marked
        && matches!(
            projected_ownership(Some(meta), owner_uid),
            ProjectedOwnership::OwnedBySelf
        )
}
