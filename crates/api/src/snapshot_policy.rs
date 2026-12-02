//! The `SnapshotPolicy` CRD — the *recipe*. Idempotent; runs nothing on its own.
//! ADR-0001 §3.3, ADR-0003 §4.8.

use crate::backend::NfsVolume;
use crate::common::{
    CredentialProjection, CronSpec, DeletionPolicy, Identity, MoverSpec, PodSelector,
    PvcAccessMode, RepositoryRef, ResolvedIdentity, Retention,
};
use k8s_openapi::api::batch::v1::JobSpec;
use k8s_openapi::apimachinery::pkg::apis::meta::v1::{Condition, LabelSelector};
use kube::CustomResource;
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

/// What to back up: sources, identity, retention, policy, hooks.
#[derive(CustomResource, Serialize, Deserialize, Clone, Debug, PartialEq, JsonSchema)]
#[kube(
    group = "kopiur.home-operations.com",
    version = "v1alpha1",
    kind = "SnapshotPolicy",
    plural = "snapshotpolicies",
    namespaced,
    status = "SnapshotPolicyStatus",
    shortname = "kopiasp",
    category = "kopiur",
    printcolumn = r#"{"name":"Repository","type":"string","jsonPath":".spec.repository.name"}"#,
    printcolumn = r#"{"name":"Repositories","type":"string","jsonPath":".status.repositorySummary"}"#,
    printcolumn = r#"{"name":"Last-Snapshot","type":"date","jsonPath":".status.lastSuccessfulSnapshot"}"#,
    printcolumn = r#"{"name":"Last-Verified","type":"date","jsonPath":".status.lastVerified"}"#,
    printcolumn = r#"{"name":"Suspended","type":"boolean","jsonPath":".spec.suspend"}"#,
    printcolumn = r#"{"name":"Age","type":"date","jsonPath":".metadata.creationTimestamp"}"#
)]
// §15: operator-authored spec-level CEL — exactly one of `repository` /
// `repositories` (apiserver + CI validation, complementing the shared
// validator's [`crate::validate::validate_backup_config`] check). Both are
// optional at the type level so old single-repo objects keep decoding; the
// integer-sum form matches the per-item `Source` rule's cheap-constant style.
#[schemars(extend("x-kubernetes-validations" = [{
    "rule": "(has(self.repository) ? 1 : 0) + (has(self.repositories) ? 1 : 0) == 1",
    "message": "exactly one of repository, repositories"
}]))]
#[serde(rename_all = "camelCase")]
pub struct SnapshotPolicySpec {
    /// Discriminated reference to a `Repository` or `ClusterRepository`.
    /// Mutually exclusive with `repositories` (exactly one of the two is set).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub repository: Option<RepositoryRef>,
    /// Multi-repository fan-out: every listed `Repository`/`ClusterRepository`
    /// receives its own independent backup of each source — one `Snapshot` CR +
    /// one mover Job per (source, repository) pair, so the captures are separate
    /// kopia snapshots, not copies of one another. Identity resolves per-repo
    /// under that repository's `identityDefaults`. Mutually exclusive with
    /// `repository` (exactly one of the two is set) AND with `hooks`: with N
    /// concurrent children the first finisher would run the thaw hook while the
    /// other N-1 movers still read — use a single-repo policy plus a
    /// `SnapshotReplication` when hooks are needed for a second target.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    #[schemars(length(min = 1, max = 8))]
    pub repositories: Vec<RepositoryRef>,
    /// Identity overrides — what kopia records as `username@hostname:path`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub identity: Option<Identity>,
    /// What to back up (at least one source; webhook-enforced).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    #[schemars(length(max = 100))]
    pub sources: Vec<Source>,
    /// How the source volume is captured before kopia reads it: `Snapshot` (default), `Direct`, or `Clone`.
    #[serde(default = "default_copy_method")]
    #[schemars(default = "default_copy_method")]
    pub copy_method: CopyMethod,
    /// `VolumeSnapshotClass` used when `copyMethod` snapshots/clones the source. Absent or
    /// empty both mean auto-select the default class for the source PVC's CSI driver, so a
    /// GitOps-templated value (Flux/Kustomize `${VAR}`) is safe when the variable is unset.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub volume_snapshot_class_name: Option<String>,
    /// Staging knobs for `copyMethod: Snapshot`/`Clone` (e.g. how long to wait for
    /// the CSI capture to become ready before failing the backup).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub staging: Option<StagingSpec>,
    /// Multi-PVC consistency grouping; `None` opts into independent per-PVC snapshots.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(default = "default_group_by")]
    pub group_by: Option<GroupBy>,
    /// GFS retention, enforced by the operator pruning `Snapshot` CRs.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub retention: Option<Retention>,
    /// Default `deletionPolicy` for `Snapshot` CRs created against this config.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(default = "recipe_default_deletion_policy")]
    pub default_deletion_policy: Option<DeletionPolicy>,
    /// Compression algorithm + per-extension opt-outs.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub compression: Option<Compression>,
    /// Paths/patterns kopia should skip while snapshotting.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub files: Option<Files>,
    /// Escape hatch for `kopia policy set` flags not yet modeled. The original
    /// spelling of `kopiaArgs.policySet`; set one or the other, not both. A flag
    /// Kopiur models, owns or forbids is refused at admission (a stored object
    /// carrying one keeps running and reports an `UnsupportedKopiaArgs` condition).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub extra_args: Vec<String>,
    /// Per-command escape hatch for kopia flags Kopiur does not model yet, appended
    /// to the named command. Only flags kopia's table marks unmodeled or
    /// log-only are accepted; anything Kopiur models (use the field), owns or
    /// forbids is refused at admission with the reason and the field to use.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub kopia_args: Option<KopiaArgs>,
    /// Backup-side error handling: let a snapshot complete-with-errors instead of failing outright.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error_handling: Option<ErrorHandling>,
    /// Upload parallelism (kopia's `--max-parallel-snapshots` / `--max-parallel-file-reads`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub upload: Option<Upload>,
    /// First-class backup verification; opt-in (absent ⇒ no verification runs).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub verification: Option<Verification>,
    /// Named CEL preconditions evaluated before each backup run; opt-in (absent ⇒
    /// no preflight). A failing check holds the `Snapshot` in `Pending`
    /// (`PreflightFailed`) and, after `timeout`, fails it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub preflight: Option<crate::preflight::PreflightSpec>,
    /// Pause this recipe declaratively (schedules and reconcile skip a suspended policy).
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub suspend: bool,
    /// Pre/post snapshot hooks that run in the workload, not the mover.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub hooks: Option<Hooks>,
    /// Per-recipe mover overrides (resources, cache, security context).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mover: Option<MoverSpec>,
    /// Opt-in credential-Secret projection into each backup mover's namespace (default off).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub credential_projection: Option<CredentialProjection>,
    /// Deletion semantics for the `Snapshot` CRs carrying this recipe's config label.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub deletion: Option<PolicyDeletionSpec>,
    /// Per-policy override of automatic adoption for discovered snapshots whose
    /// resolved identity matches this recipe; absent inherits the repository's
    /// `catalog.adoption` (see [`effective_adoption`](crate::common::effective_adoption)).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub adoption: Option<crate::common::SnapshotAdoption>,
}

/// The repository target(s) of a `SnapshotPolicy`, as an exactly-one-of view
/// over `spec.repository` / `spec.repositories`. Borrowed so consumers match
/// without cloning; produced by [`policy_repositories`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PolicyRepositories<'a> {
    /// The classic single-repo shape (`spec.repository`).
    Single(&'a RepositoryRef),
    /// The multi-repository fan-out shape (`spec.repositories`, 1–8 entries).
    Multi(&'a [RepositoryRef]),
}

/// THE exactly-one-of resolver for a policy's repository target(s).
///
/// Never panics: a stored CR can carry garbage (both set, or neither — e.g. a
/// write that raced an old CRD schema), so the invalid shapes come back as
/// [`ValidationError::PolicyRepositoryExactlyOne`] for the caller's defensive
/// error path rather than as an `unwrap` in a reconciler.
///
/// ```
/// use kopiur_api::snapshot_policy::{PolicyRepositories, policy_repositories};
///
/// let spec: kopiur_api::SnapshotPolicySpec = serde_json::from_value(serde_json::json!({
///     "repository": { "kind": "Repository", "name": "r" },
///     "sources": [ { "pvc": { "name": "d" } } ],
/// }))
/// .unwrap();
/// assert!(matches!(
///     policy_repositories(&spec),
///     Ok(PolicyRepositories::Single(r)) if r.name == "r"
/// ));
/// ```
pub fn policy_repositories(
    spec: &SnapshotPolicySpec,
) -> Result<PolicyRepositories<'_>, crate::error::ValidationError> {
    match (&spec.repository, spec.repositories.is_empty()) {
        (Some(single), true) => Ok(PolicyRepositories::Single(single)),
        (None, false) => Ok(PolicyRepositories::Multi(&spec.repositories)),
        (Some(_), false) => {
            Err(crate::error::ValidationError::PolicyRepositoryExactlyOne { got: "both" })
        }
        (None, true) => {
            Err(crate::error::ValidationError::PolicyRepositoryExactlyOne { got: "neither" })
        }
    }
}

/// The single repository a policy targets, for code paths that genuinely cannot take
/// a multi-repository policy.
///
/// The multi-repo arm returns
/// [`ValidationError::PolicySingleRepositoryRequired`](crate::error::ValidationError::PolicySingleRepositoryRequired)
/// so a consumer that needs "the one repository" fails LOUDLY instead of silently
/// picking repository #1. Multi-repo policies address per-repository work through each
/// child `Snapshot`'s `spec.repository` pin ([`crate::snapshot::effective_repository_ref`]);
/// callers that can handle both shapes should match [`policy_repositories`] instead.
/// Callers that treat multi as "no single answer" (e.g. the restore readiness gate's
/// non-fatal repository lookup) `.ok()` this deliberately.
pub fn single_repository_ref(
    spec: &SnapshotPolicySpec,
) -> Result<&RepositoryRef, crate::error::ValidationError> {
    match policy_repositories(spec)? {
        PolicyRepositories::Single(r) => Ok(r),
        PolicyRepositories::Multi(_) => {
            Err(crate::error::ValidationError::PolicySingleRepositoryRequired)
        }
    }
}

/// Tolerant iterator over every repository ref a policy names — whatever exists, in
/// `repository`-then-`repositories` order, no validity judgment. For any-of predicates
/// (watch mappers, repo-edit guards, tenancy loops) that must not error on a malformed CR.
pub fn repository_refs(spec: &SnapshotPolicySpec) -> impl Iterator<Item = &RepositoryRef> {
    spec.repository.iter().chain(spec.repositories.iter())
}

/// Whether this policy uses the multi-repository fan-out shape.
pub fn is_multi_repo(spec: &SnapshotPolicySpec) -> bool {
    !spec.repositories.is_empty()
}

/// The repository a `fromPolicy` restore reads, resolved from the policy's
/// repository set + the restore's optional explicit `spec.repository`.
/// **Pure** — the resolver backstop shared with the M9 webhook mirror, so the
/// two can never disagree.
///
/// - **Explicit selection** — it must be a MEMBER of the policy's repository
///   set (compared by normalized [`repo_key`](crate::common::repo_key); the
///   explicit ref resolves relative to `restore_ns`, the members relative to
///   `policy_ns`), else
///   [`ValidationError`](crate::error::ValidationError::RestoreRepositoryNotInPolicy):
///   a typo'd ref must not silently read a repository the recipe never wrote
///   to. A member ref is returned verbatim (the caller resolves it in the
///   restore's namespace, exactly as an explicit ref always has been).
/// - **No selection, single-repo** — the policy's one repository, verbatim.
/// - **No selection, multi-repo** —
///   [`ValidationError::RestoreRepositorySelectionRequired`](crate::error::ValidationError::RestoreRepositorySelectionRequired),
///   naming every valid choice; repository #1 is never guessed (the N
///   repositories are independent captures that can diverge).
pub fn select_restore_repository(
    policy: &SnapshotPolicySpec,
    policy_name: &str,
    policy_ns: &str,
    explicit: Option<&RepositoryRef>,
    restore_ns: &str,
) -> Result<RepositoryRef, crate::error::ValidationError> {
    use crate::common::repo_key;
    let repos = policy_repositories(policy)?;
    let members: Vec<&RepositoryRef> = match repos {
        PolicyRepositories::Single(r) => vec![r],
        PolicyRepositories::Multi(rs) => rs.iter().collect(),
    };
    let valid = || {
        members
            .iter()
            .map(|m| repo_key(m, policy_ns))
            .collect::<Vec<_>>()
            .join(", ")
    };
    match explicit {
        Some(given) => {
            let given_key = repo_key(given, restore_ns);
            if members.iter().any(|m| repo_key(m, policy_ns) == given_key) {
                Ok(given.clone())
            } else {
                Err(
                    crate::error::ValidationError::RestoreRepositoryNotInPolicy {
                        given: given_key,
                        policy: policy_name.to_string(),
                        valid: valid(),
                    },
                )
            }
        }
        None => match repos {
            PolicyRepositories::Single(r) => Ok(r.clone()),
            PolicyRepositories::Multi(_) => Err(
                crate::error::ValidationError::RestoreRepositorySelectionRequired {
                    policy: policy_name.to_string(),
                    valid: valid(),
                },
            ),
        },
    }
}

/// Deletion semantics for the `Snapshot`s carrying a `SnapshotPolicy`'s config
/// label (sub-object per docs/src/content/docs/dev/api-conventions.md §4 so future deletion
/// knobs slot in without API breakage). Mirrors `SnapshotSchedule`'s
/// [`ScheduleDeletionSpec`](crate::snapshot_schedule::ScheduleDeletionSpec).
#[derive(Serialize, Deserialize, Clone, Copy, Debug, PartialEq, Eq, Default, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct PolicyDeletionSpec {
    /// Consulted by the Snapshot finalizer when the deletion is external and the
    /// owning `SnapshotPolicy` is gone. Absent resolves to `Retain`.
    #[serde(default = "default_on_policy_delete")]
    #[schemars(default = "default_on_policy_delete")]
    pub on_policy_delete: crate::common::PolicyDeletePolicy,
}

fn default_on_policy_delete() -> crate::common::PolicyDeletePolicy {
    crate::common::PolicyDeletePolicy::Retain
}

/// The effective cascade policy for a `SnapshotPolicy`: `spec.deletion.onPolicyDelete`
/// when the sub-object is present, else `Retain`. (A default nested under an
/// ABSENT optional sub-object does not materialize server-side — every read
/// goes through this resolver.)
pub fn effective_on_policy_delete(
    deletion: Option<&PolicyDeletionSpec>,
) -> crate::common::PolicyDeletePolicy {
    deletion.map(|d| d.on_policy_delete).unwrap_or_default()
}

/// A single backup source; exactly one of `pvc`, `pvcSelector`, `nfs`, `stream`
/// (webhook-enforced).
// The exactly-one-of rule is written as an integer sum of `has()` ternaries rather
// than `[...].filter(x,x).size()==1`: the apiserver estimates per-item CEL cost ×
// `maxItems`, and a list-construction + lambda `filter` blows the budget on the
// repeating `sources` list. The sum form is a cheap constant per item.
// `Default` is derived purely for construction ergonomics: `Source` is built as an
// exhaustive struct literal in ~20 places, and every added field would otherwise have
// to be spelled out at each one. An all-`None` `Source` is not a valid spec (the CEL
// rule above demands exactly one of pvc/pvcSelector/nfs/stream) and admission rejects it.
//
// The forms stay sibling `Option`s rather than an externally-tagged enum because they
// SHARE the `sourcePath*`/`readOnly` keys (see `crate::validate::validate_source`), which
// an enum could only express with a `#[serde(flatten)]` kube's structural-schema rewriter
// cannot represent. The type-safety thesis is upheld one layer up instead: [`source_shape`]
// resolves this struct into the [`SourceShape`] enum, and every reconcile path matches on
// THAT exhaustively — so a fifth form cannot compile until each handler accounts for it.
#[derive(Serialize, Deserialize, Clone, Debug, Default, PartialEq, JsonSchema)]
#[schemars(extend("x-kubernetes-validations" = [{
    "rule": "(has(self.pvc) ? 1 : 0) + (has(self.pvcSelector) ? 1 : 0) + (has(self.nfs) ? 1 : 0) + (has(self.stream) ? 1 : 0) == 1",
    "message": "exactly one of pvc, pvcSelector, nfs, stream"
}]))]
#[serde(rename_all = "camelCase")]
pub struct Source {
    /// Single PVC by name. Mutually exclusive with `pvcSelector`/`nfs`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pvc: Option<PvcSource>,
    /// Label/namespace selector matching many PVCs. Mutually exclusive with `pvc`/`nfs`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pvc_selector: Option<PvcSelector>,
    /// An inline NFS export to back up directly. Mutually exclusive with `pvc`/`pvcSelector`/`stream`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub nfs: Option<NfsVolume>,
    /// Capture a command's standard output as one virtual file — a logical backup
    /// (`pg_dumpall`, `mysqldump`, …) rather than a volume copy. Mutually exclusive
    /// with `pvc`/`pvcSelector`/`nfs`. No volume is mounted; the mover execs the
    /// command in a running workload Pod and streams its stdout straight into kopia.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub stream: Option<StreamSource>,
    /// Mount the source read-only (default `true`; kopia only ever reads it).
    ///
    /// Set `false` **only** to make `fsGroup` work on the source. The kubelet applies
    /// `fsGroup` by recursively `chgrp`-ing the volume and adding group-write — and it
    /// skips that walk entirely on a read-only mount, which is why a mover
    /// `fsGroup`/`fsGroupChangePolicy` otherwise has no effect here. Under
    /// `copyMethod: Snapshot`/`Clone` the walk rewrites the throwaway staged PVC and
    /// never touches your data. Under `copyMethod: Direct` it rewrites the LIVE volume,
    /// which requires `acknowledgeLiveMutation`.
    ///
    /// Not supported on an `nfs` source: the kubelet does not apply `fsGroup` to
    /// in-tree NFS volumes at all, so a read-write mount would grant nothing.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(default = "default_source_read_only")]
    pub read_only: Option<bool>,
    /// Acknowledges that `copyMethod: Direct` + `readOnly: false` lets the kubelet
    /// recursively `chgrp` the **live** volume to the mover's `fsGroup` and make it
    /// group-writable — permanently, while the workload is running. Required for that
    /// combination alone.
    ///
    /// Ignored (not rejected) otherwise: it is an acknowledgement, never harmful to
    /// carry, and rejecting a stale one would make switching `copyMethod` between
    /// `Direct` and `Snapshot`/`Clone` a two-step edit in both directions.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub acknowledge_live_mutation: Option<bool>,
    /// What kopia records as the source path (default `/pvc/<name>`, or the NFS export `path`).
    ///
    /// On a `pvcSelector` source this is a footgun. It is ONE literal path, so
    /// it works only while the selector matches exactly one PVC; the moment a
    /// second PVC matches, both would land on that same kopia source, merging
    /// their histories into one stream where they also prune each other, so the
    /// BACKUP is refused at run time and no further snapshots are minted for
    /// that source.
    ///
    /// Watch the failed schedule fire, not verification: the earlier snapshots
    /// remain at that path, so verification keeps passing while backups have
    /// stopped. (Verification only fails on a path that never received a
    /// backup.) Prefer `sourcePathStrategy`, which derives a distinct path per
    /// PVC, or put the override on its own `pvc:` source.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(length(max = 4096))]
    pub source_path_override: Option<String>,
    /// How a `pvcSelector`-matched PVC's source path is derived (`pvcName` vs `pvcNamespacedName`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(default = "default_source_path_strategy")]
    pub source_path_strategy: Option<SourcePathStrategy>,
}

/// The virtual directory a stream source's single file lives under, so a streamed
/// artifact can never collide with a PVC source's `/pvc/<name>` namespace.
pub const STREAM_SOURCE_ROOT: &str = "/stream";

/// Capture a command's standard output as ONE virtual file inside a normal kopia
/// snapshot — the logical-backup source (`pg_dumpall`, `mysqldump`, …).
///
/// Nothing is mounted: the mover execs `workloadExec.command` in a running workload
/// Pod and pipes its stdout directly into `kopia snapshot create --stdin-file`. The
/// snapshot root is a virtual directory at `/stream/<fileName>` (override with
/// `sourcePathOverride`) containing exactly that one file.
///
/// The command runs in the WORKLOAD's container, so it uses the database credentials
/// already present there; the mover never hands it repository credentials.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct StreamSource {
    /// Name of the single virtual file stored in the snapshot (e.g. `postgres.sql`).
    ///
    /// Must be ONE file name: no `/`, and not `.` or `..`. kopia stores this string
    /// verbatim as the entry name and does not sanitize it, so a path-shaped value
    /// would make a later `kopia restore` write OUTSIDE its destination directory.
    #[schemars(length(min = 1, max = 255))]
    pub file_name: String,
    /// The producer: what to run, and where. Its stdout IS the backup data.
    pub workload_exec: StreamExec,
}

/// Exec a command in exactly one running workload Pod, streaming one of its
/// standard streams. Used as the producer of a `stream` backup source and as the
/// consumer of a `streamExec` restore target.
///
/// Exactly one RUNNING Pod must match `podSelector`: zero, several, or only
/// not-running matches are named failures, never an arbitrary pick — a backup that
/// silently dumped a different replica than intended is worse than one that stops.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct StreamExec {
    /// Standard label selector identifying the workload Pod, resolved in the
    /// `SnapshotPolicy`'s (or `Restore`'s) own namespace. Must not be empty — an
    /// empty selector matches every Pod in the namespace.
    pub pod_selector: LabelSelector,
    /// Container to exec in; absent uses the Pod's default container.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub container: Option<String>,
    /// The argv to execute. NOT a shell line: element 0 is the program, so use
    /// `["sh", "-ec", "..."]` explicitly if you want shell semantics.
    ///
    /// Reference credentials through the container's existing environment or mounted
    /// Secrets — never inline them here. This argv is copied into the mover Pod's
    /// spec, so anyone with `pods:get` in the namespace can read it.
    #[schemars(length(min = 1))]
    pub command: Vec<String>,
    /// Go duration bounding the command (e.g. `2h`; default `1h`). On expiry the
    /// command is abandoned and the run fails, leaving no snapshot behind.
    ///
    /// The same bound applies whether this exec is a backup's producer or a
    /// `streamExec` restore's consumer.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(default = "default_stream_timeout")]
    pub timeout: Option<String>,
}

/// schemars default for [`StreamExec::timeout`] —
/// [`DEFAULT_STREAM_TIMEOUT_SECS`](crate::consts::DEFAULT_STREAM_TIMEOUT_SECS)
/// (`1h`) rendered as the Go duration string the field takes.
///
/// Context-free per api-conventions §4a: BOTH resolution sites (the backup Job
/// build in `snapshot::build` and the restore Job build in `restore`) map an
/// absent — or unparseable — `timeout` to exactly that constant, and the field
/// means the same thing as a producer and as a consumer, so materializing `1h`
/// server-side changes no behavior. A unit test pins `"1h"` to the constant.
fn default_stream_timeout() -> Option<String> {
    Some("1h".to_string())
}

/// The four mutually-exclusive forms a [`Source`] can take, resolved from its
/// sibling `Option`s.
///
/// THE point of this type: `Source` must stay a struct of `Option`s on the wire (the
/// forms share `sourcePath*`/`readOnly` keys), but every reconcile path matches on
/// this enum EXHAUSTIVELY — so a fifth source form cannot compile until backup Job
/// construction, validation, and identity resolution each account for it. Borrowed,
/// so callers match without cloning.
///
/// Not to be confused with the private `expand::SourceShape`, a narrower classifier
/// used only by [`restore_source_path`](crate::expand::restore_source_path): that one
/// answers "can this source's kopia path be derived from the restore's target PVC?",
/// keeps only the fields that decision needs, and tolerates a malformed stored object
/// with an `Invalid` arm where this resolver returns a
/// [`ValidationError`](crate::error::ValidationError). Adding a form here means adding
/// an arm there.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum SourceShape<'a> {
    /// One PVC named directly.
    Pvc(&'a PvcSource),
    /// A label/namespace selector matching many PVCs (fans out into child Snapshots).
    PvcSelector(&'a PvcSelector),
    /// An inline NFS export read directly.
    Nfs(&'a NfsVolume),
    /// A command whose stdout is captured as one virtual file.
    Stream(&'a StreamSource),
}

impl SourceShape<'_> {
    /// Stable discriminant string for status, metrics, and messages.
    pub fn kind_str(&self) -> &'static str {
        match self {
            SourceShape::Pvc(_) => "pvc",
            SourceShape::PvcSelector(_) => "pvcSelector",
            SourceShape::Nfs(_) => "nfs",
            SourceShape::Stream(_) => "stream",
        }
    }
}

/// THE exactly-one-of resolver for a [`Source`]'s form.
///
/// Never panics: a stored CR can carry an invalid shape (none set, or several — e.g. a
/// write that raced an old CRD schema), so those come back as a
/// [`ValidationError`](crate::error::ValidationError) for the caller's error path rather
/// than as an `unwrap` in a reconciler. Mirrors
/// [`policy_repositories`](crate::snapshot_policy::policy_repositories).
///
/// ```
/// use kopiur_api::snapshot_policy::{Source, SourceShape, PvcSource, source_shape};
///
/// let s = Source { pvc: Some(PvcSource { name: "data".into() }), ..Default::default() };
/// assert!(matches!(source_shape(&s), Ok(SourceShape::Pvc(p)) if p.name == "data"));
///
/// // Nothing set is a named error, never a silent default.
/// assert!(source_shape(&Source::default()).is_err());
/// ```
pub fn source_shape(source: &Source) -> Result<SourceShape<'_>, crate::error::ValidationError> {
    let set: Vec<&'static str> = [
        ("pvc", source.pvc.is_some()),
        ("pvcSelector", source.pvc_selector.is_some()),
        ("nfs", source.nfs.is_some()),
        ("stream", source.stream.is_some()),
    ]
    .into_iter()
    .filter_map(|(name, present)| present.then_some(name))
    .collect();

    match set.as_slice() {
        [] => Err(crate::error::ValidationError::MissingRequiredField {
            field: "source.pvc, source.pvcSelector, source.nfs, or source.stream".to_string(),
        }),
        [first, second, ..] => Err(crate::error::ValidationError::MutuallyExclusive {
            a: (*first).to_string(),
            b: (*second).to_string(),
            context: "snapshot source".to_string(),
        }),
        // Exactly one is set; return the one that is. The `expect`s cannot fire —
        // each arm is reached only when its own `is_some()` put the name in `set`.
        ["pvc"] => Ok(SourceShape::Pvc(source.pvc.as_ref().expect("pvc is set"))),
        ["pvcSelector"] => Ok(SourceShape::PvcSelector(
            source.pvc_selector.as_ref().expect("pvcSelector is set"),
        )),
        ["nfs"] => Ok(SourceShape::Nfs(source.nfs.as_ref().expect("nfs is set"))),
        ["stream"] => Ok(SourceShape::Stream(
            source.stream.as_ref().expect("stream is set"),
        )),
        // Unreachable: `set` is built from exactly the four names above.
        [other] => Err(crate::error::ValidationError::InvalidFieldValue {
            field: "spec.sources[]".to_string(),
            reason: format!("unknown source form `{other}`"),
        }),
    }
}

/// The kopia source path a stream source records by default: `/stream/<fileName>`.
/// Deliberately distinct from a PVC source's `/pvc/<name>` so a streamed artifact and
/// a volume backup can never share a kopia identity.
pub fn stream_source_path(stream: &StreamSource) -> String {
    format!("{STREAM_SOURCE_ROOT}/{}", stream.file_name)
}

/// A single backup source addressed by PVC name.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Eq, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct PvcSource {
    /// Name of the `PersistentVolumeClaim` to back up (in the `SnapshotPolicy`'s namespace).
    pub name: String,
}

/// Selects PVCs across namespaces by label.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct PvcSelector {
    /// Namespace scope; only the policy's own namespace is allowed (a mover can only mount PVCs there).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub namespace_selector: Option<NamespaceSelector>,
    /// Standard Kubernetes label selector matching the PVCs to include.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub label_selector: Option<LabelSelector>,
}

/// Restricts a `PvcSelector` to an explicit set of namespaces.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Eq, Default, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct NamespaceSelector {
    /// Namespace names; may only name the policy's own namespace (empty means the same).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub match_names: Vec<String>,
}

/// serde/schemars `default` for [`SnapshotPolicySpec::copy_method`] — **`Snapshot`**.
///
/// `Snapshot` (point-in-time CSI `VolumeSnapshot` staging) is the default because it
/// is **crash-consistent**: kopia reads a frozen point-in-time capture instead of a
/// live, possibly-mid-write PVC, which matters most for databases and other stateful
/// apps. It requires the CSI external-snapshotter stack plus a `VolumeSnapshotClass`
/// for the source's driver. `Direct` (read the live PVC) remains available and is the
/// right choice for non-CSI/static sources (e.g. hostPath, some NFS setups) or when the
/// snapshot stack isn't installed — set `copyMethod: Direct` explicitly to opt in. If
/// the CSI stack is missing under the `Snapshot` default, the operator fails loud: the
/// `Snapshot`/`SnapshotPolicy` status condition and Warning Event spell out exactly
/// what to install or which field to set (see `crates/controller/src/io/staging/messages.rs`).
///
/// A named fn so it backs BOTH `#[serde(default = ...)]` and `#[schemars(default = ...)]`,
/// which is what makes schemars 1 emit a real OpenAPI `default:` in the generated CRD.
fn default_copy_method() -> CopyMethod {
    CopyMethod::Snapshot
}

/// The default OS-artifact exclude set for `Files.ignore_rules` — filesystem/NAS
/// junk that is never intentional user data, so excluding it by default is
/// additive-safe. Per-entry rationale:
///
/// - `/lost+found` — root-anchored ext4/fsck recovery dir. Anchored (leading
///   `/`) so a *nested* user directory named `lost+found` is left alone; only
///   the source root's own fsck dir is excluded.
/// - `System Volume Information`, `$RECYCLE.BIN` — Windows/SMB-client
///   artifacts that show up on samba-share-backed PVCs.
/// - `@eaDir` — Synology NAS extended-attribute/thumbnail metadata junk.
/// - `.snapshot` — NAS-exposed snapshot pseudo-directories (NetApp-style).
///   Deliberately **unanchored** (no leading `/`): these appear at *every*
///   level of a NetApp-backed export, not just the root, and backing one up
///   recursively would multiply the backup size by re-capturing older
///   snapshot generations as regular file data. Flip side: a legitimate
///   directory named `.snapshot` at any depth is also excluded — set
///   `ignoreRules` explicitly if you have one (your list replaces the default).
///
/// A named fn so it backs BOTH `#[serde(default = ...)]` (the common case: an
/// absent `files:` block, handled by the controller glue in
/// `kopiur_mover::workspec` since the apiserver only server-side-defaults
/// NESTED fields when the parent object is present) AND
/// `#[schemars(default = ...)]` (so the default is visible in the generated
/// CRD schema / `kubectl explain`, and applies when `files: {}` is present
/// without `ignoreRules`). ONE source of truth for both layers.
pub fn default_ignore_rules() -> Vec<String> {
    vec![
        "/lost+found".to_string(),
        "System Volume Information".to_string(),
        "$RECYCLE.BIN".to_string(),
        "@eaDir".to_string(),
        ".snapshot".to_string(),
    ]
}

/// Volume snapshot copy method. Closed enum. ADR §3.3.
///
/// ```
/// use kopiur_api::CopyMethod;
///
/// // Defaults to crash-consistent CSI VolumeSnapshot staging.
/// assert_eq!(CopyMethod::default(), CopyMethod::Snapshot);
/// // Serializes as a bare PascalCase string (no external tagging — it has no payload).
/// assert_eq!(serde_json::to_value(CopyMethod::Snapshot).unwrap(), "Snapshot");
/// assert_eq!(serde_json::to_value(CopyMethod::Direct).unwrap(), "Direct");
/// ```
#[derive(Serialize, Deserialize, Clone, Copy, Debug, PartialEq, Eq, Default, JsonSchema)]
pub enum CopyMethod {
    /// Point-in-time CSI volume snapshot (the default; requires the CSI snapshot stack + a `VolumeSnapshotClass`).
    #[default]
    Snapshot,
    /// CSI volume clone of the source (opt-in; requires a cloning-capable CSI driver). Mounted per `sources[].readOnly` — read-only by default.
    Clone,
    /// Read the live PVC directly with no intermediate snapshot/clone (opt-in; works on any storage, no CSI required).
    Direct,
}

/// `SnapshotPolicy.spec.staging` — knobs for the CSI capture (`copyMethod:
/// Snapshot`/`Clone`) that runs before the mover. A sub-object so future staging
/// fields slot in without API breakage.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Eq, Default, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct StagingSpec {
    /// How long each staging phase may take before the backup is failed (Go-style
    /// duration like `10m` or `1h`; default `10m`): first the staged
    /// `VolumeSnapshot` becoming `readyToUse` (measured from its creation), then —
    /// on an `Immediate`-binding StorageClass — the staged PVC binding (a fresh
    /// budget measured from the PVC's creation, covering the CSI restore/clone).
    /// A transient CSI/snapshot-controller error during either wait is retried,
    /// never fatal on its own — only this deadline fails staging. A zero duration
    /// (`0`/`0s`) waits indefinitely. Raise this for backends whose snapshots or
    /// clones take long (e.g. cloud snapshots of large volumes, CephFS full clones
    /// of small-file-heavy volumes).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub timeout: Option<String>,
    /// StorageClass for the **staged PVC** — the temporary PVC restored from the
    /// CSI `VolumeSnapshot` (`copyMethod: Snapshot`) or cloned from the source
    /// (`copyMethod: Clone`). Absent ⇒ the staged PVC copies the source PVC's
    /// class. A statically-provisioned source whose class can't provision its CSI
    /// driver (no class, a class with no StorageClass object, or a
    /// `kubernetes.io/no-provisioner` placeholder) instead gets a StorageClass of
    /// the driver named in its bound PV — the only one, else the cluster default
    /// among several (set this field when neither exists; `copyMethod: Clone`
    /// can't stage such a source). Must belong to the **same CSI driver** as the
    /// source (staging fails fast on a mismatch). Flagship use: a rook-ceph CephFS class with
    /// `backingSnapshot: "true"`, which mounts the snapshot shallowly
    /// (metadata-only, near-instant, read-only) instead of running a full
    /// subvolume clone that can take many minutes on small-file-heavy volumes.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub storage_class_name: Option<String>,
    /// Access modes for the staged PVC. Empty ⇒ copy the source PVC's modes.
    /// `[ReadOnlyMany]` pairs with snapshot-backed read-only classes (e.g. CephFS
    /// `backingSnapshot`); the mover mounts the staged PVC read-only to match, and
    /// rejects it at admission if a source sets `readOnly: false` (a read-only stage
    /// cannot be mounted read-write).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub access_modes: Vec<PvcAccessMode>,
}

/// Multi-PVC grouping strategy. Defaults to a consistent group snapshot across
/// all PVCs; set `None` *explicitly* to accept independent per-PVC snapshots,
/// because a silent per-PVC fallback would produce inconsistent backups.
#[derive(Serialize, Deserialize, Clone, Copy, Debug, PartialEq, Eq, Default, JsonSchema)]
pub enum GroupBy {
    /// Consistent group snapshot across all PVCs (default for multi-PVC).
    #[default]
    VolumeGroupSnapshot,
    /// Opt into independent per-PVC snapshots.
    None,
}

/// schemars default for `PvcSnapshotPolicy::group_by` — the consistent group
/// snapshot. Returns the field's `Option` type so schemars emits the schema
/// `default:` (`VolumeGroupSnapshot`) for `kubectl explain`.
fn default_group_by() -> Option<GroupBy> {
    Some(GroupBy::VolumeGroupSnapshot)
}

/// How a selector-matched PVC's source path is derived. Only relevant for
/// `pvcSelector` sources, where one recipe expands to many PVCs and each needs a
/// distinct kopia source path. Defaults to `PvcName`.
#[derive(Serialize, Deserialize, Clone, Copy, Debug, PartialEq, Eq, Default, JsonSchema)]
pub enum SourcePathStrategy {
    /// Path derived from the PVC name alone (default).
    #[default]
    PvcName,
    /// Path derived from `<namespace>/<name>` to disambiguate same-named PVCs across namespaces.
    PvcNamespacedName,
}

/// schemars default for `PvcSnapshotPolicy::source_path_strategy` — `PvcName`.
/// Returns the field's `Option` type so schemars emits the schema `default:`.
fn default_source_path_strategy() -> Option<SourcePathStrategy> {
    Some(SourcePathStrategy::PvcName)
}

/// schemars default for `Source::read_only` — a backup source is read-only unless the
/// user asks otherwise. Returns the field's `Option` type so schemars emits the schema
/// `default: true` for `kubectl explain`. Paired with `source_read_only()`, which
/// resolves absent to exactly this value at the mount site — the pairing is what makes
/// a schema default safe to advertise (see `Repository`'s health defaults).
fn default_source_read_only() -> Option<bool> {
    Some(true)
}

/// Whether a source is mounted read-only. THE resolver for `Source::read_only`'s
/// absent case, so the CRD's advertised `default: true` and the mount agree by
/// construction rather than by coincidence.
pub fn source_read_only(source: &Source) -> bool {
    source.read_only.unwrap_or(true)
}

/// Whether this source's mount lets the kubelet rewrite the **live** workload volume:
/// a writable mount with no staging in front of it.
///
/// `copyMethod: Snapshot`/`Clone` interpose a throwaway staged PVC, so the kubelet's
/// recursive `fsGroup` chgrp lands on a copy that is deleted when the run ends. Only
/// `Direct` mounts the workload's own PVC, where that same walk permanently rewrites
/// group ownership on production data. Pure, and the single definition of the hazard.
///
/// An `nfs` source is excluded, and not merely because [`validate_source`] rejects a
/// writable one anyway: the kubelet does not apply `fsGroup` to in-tree NFS volumes at
/// all, so no walk ever happens and this predicate's premise is simply false there.
/// Answering `true` would also make admission emit two errors for one mistake, the
/// second of them advice — "set `acknowledgeLiveMutation`" — that could never make the
/// configuration valid.
///
/// [`validate_source`]: crate::validate::validate_source
pub fn source_mutates_live_volume(copy_method: CopyMethod, source: &Source) -> bool {
    matches!(copy_method, CopyMethod::Direct)
        && !source_read_only(source)
        && (source.pvc.is_some() || source.pvc_selector.is_some())
}

/// schemars default for `PvcSnapshotPolicy::default_deletion_policy` — `Delete`,
/// the deletion policy produced `Snapshot` CRs inherit. Returns the field's
/// `Option` type so schemars emits the schema `default:`.
fn recipe_default_deletion_policy() -> Option<crate::common::DeletionPolicy> {
    Some(crate::common::DeletionPolicy::Delete)
}

/// Compression policy.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Eq, Default, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct Compression {
    /// kopia compressor name (e.g. `zstd`); absent leaves kopia's default.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub compressor: Option<String>,
    /// Filename globs to leave uncompressed (e.g. already-compressed media).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub never_compress: Vec<String>,
}

/// File-ignore policy.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Eq, Default, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct Files {
    /// Filename/path globs to exclude from the snapshot (e.g. `*.tmp`, `*/cache/*`).
    /// Absent ⇒ [`default_ignore_rules`] (OS-artifact junk: `/lost+found`,
    /// `System Volume Information`, `$RECYCLE.BIN`, `@eaDir`, `.snapshot`). An
    /// explicit list REPLACES the default wholesale (re-add any entries you
    /// still want); explicit `ignoreRules: []` opts fully out. NOT
    /// `skip_serializing_if` — an explicit empty list must round-trip as `[]`,
    /// not vanish back to "absent" (which would silently resurrect the
    /// default on the next parse).
    #[serde(default = "default_ignore_rules")]
    #[schemars(default = "default_ignore_rules")]
    pub ignore_rules: Vec<String>,
    /// Honor `CACHEDIR.TAG`.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub ignore_cache_dirs: bool,
    /// Skip taking a new snapshot when the source is identical to the previous one.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub ignore_identical_snapshots: bool,
}

/// Backup-side error-handling policy: let kopia complete a snapshot with errors rather than aborting.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Eq, Default, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct ErrorHandling {
    /// Continue the snapshot when a file cannot be read (`--ignore-file-errors`).
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub ignore_file_errors: bool,
    /// Continue the snapshot when a directory cannot be read (`--ignore-dir-errors`).
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub ignore_dir_errors: bool,
    /// Continue past entries of unknown type (`--ignore-unknown-types`).
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub ignore_unknown_types: bool,
    /// Abort the snapshot at the first error instead of collecting and
    /// continuing (`snapshot create --fail-fast`; kopia default: false). This
    /// is a `snapshot create` argv flag, not a `policy set` knob, but lives
    /// beside its semantic opposites (`ignore*Errors`) for discoverability.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub fail_fast: bool,
}

/// Upload parallelism (kopia's upload policy); absent knobs leave kopia's default.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Eq, Default, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct Upload {
    /// `--max-parallel-snapshots`: how many sources snapshot concurrently.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_parallel_snapshots: Option<i64>,
    /// `--max-parallel-file-reads`: file-read concurrency within a snapshot.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_parallel_file_reads: Option<i64>,
    /// `snapshot create --upload-limit-mb`: abort the snapshot once this many
    /// MB have been uploaded (kopia default: 0 — unlimited). Named `limitMb`
    /// rather than `uploadLimitMb` to avoid the `upload.uploadLimitMb` stutter;
    /// like `failFast`, this is a `snapshot create` argv flag, not a `policy
    /// set` knob, but lives here beside its parallelism siblings.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub limit_mb: Option<i64>,
    /// `snapshot create --force-hash`: re-read and re-hash this percentage of files
    /// (0–100) even when their size and modification time match the previous
    /// snapshot. kopia normally reuses the previous snapshot's content for such a
    /// file without reading it, so a file rewritten in place without its mtime
    /// moving (MariaDB/InnoDB's `ib_logfile0`, Aria logs) is backed up STALE.
    /// `100` is the only value that guarantees every file is read; lower values
    /// pick files at random and only bound how stale one can get. Costs a full
    /// read of the volume per snapshot (uploads stay deduplicated). Absent:
    /// kopia's default, 0.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(range(max = 100))]
    pub force_hash_percent: Option<u8>,
}

/// Per-command extra kopia flags (the escape hatch), checked against Kopiur's
/// reviewed kopia flag table at admission.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Eq, Default, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct KopiaArgs {
    /// Appended to `kopia policy set` for each source's policy. The same list as
    /// the legacy `spec.extraArgs`; set one of the two.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub policy_set: Vec<String>,
    /// Appended to `kopia snapshot create` on every backup run.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub snapshot_create: Vec<String>,
}

/// First-class backup verification proving snapshots are restorable; opt-in, with quick and deep tiers.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Eq, Default, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct Verification {
    /// Quick (blob-level) verification tier; absent ⇒ no quick verification. Its cron
    /// lives under `quick.schedule` (matching `deep.schedule`), see [`QuickVerification`].
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub quick: Option<QuickVerification>,
    /// Schedule + knobs for the rarer scratch-restore test; absent ⇒ no deep verification.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub deep: Option<DeepVerification>,
    /// CEL pass/fail predicate over the verify result; applies to both tiers.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub success_expr: Option<String>,
    /// How many files `quick` verifies fully (`--verify-files-percent`); absent leaves kopia's default.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub verify_files_percent: Option<u8>,
}

/// Quick (blob-level) verification tier: schedule for the frequent `kopia snapshot verify`.
///
/// A wrapper so this tier's shape matches `deep` — the cron lives at
/// `quick.schedule.cron` (GitHub #174). `schedule` is deliberately `Option` for
/// decode-tolerance: an already-persisted old-shape `quick: { cron: ... }` object
/// still decodes (serde ignores the unknown `cron` key) as `schedule: None` rather
/// than failing typed serde — a hard decode failure would wedge the SnapshotPolicy
/// reflector and poison SnapshotPolicy admission cluster-wide. New writes with the
/// old shape are rejected at admission by the shared validator, which points at the
/// move. A persisted `schedule: None` means the quick tier is disabled until updated.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Eq, Default, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct QuickVerification {
    /// Cron + jitter + timezone for the frequent blob-level verify; absent ⇒ quick tier disabled.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub schedule: Option<CronSpec>,
    /// `--parallel`: verification parallelism (kopia default: 8).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub parallel: Option<u32>,
    /// `--file-parallelism`: parallelism for file verification (kopia default: unset).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub file_parallelism: Option<u32>,
    /// `--file-queue-length`: queue length for file verification (kopia default: 20000).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub file_queue_length: Option<u32>,
    /// `--max-errors`: stop after this many errors (kopia default: 0, meaning stop
    /// at the first error).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_errors: Option<u32>,
}

/// Deep (scratch-restore) verification: restore the latest snapshot into an ephemeral volume, then discard.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Eq, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct DeepVerification {
    /// Cron + jitter for the deep restore-test (e.g. weekly).
    pub schedule: CronSpec,
    /// StorageClass for the ephemeral scratch PVC; absent uses the cluster default (only with `capacity`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub storage_class_name: Option<String>,
    /// Size of the ephemeral scratch PVC (e.g. `10Gi`); absent falls back to a node-ephemeral `emptyDir`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub capacity: Option<String>,
    /// `restore --parallel`: restore parallelism for the scratch-restore (deep verify
    /// IS a restore under the hood); absent leaves kopia's default.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub parallel: Option<u32>,
}

/// Pre/post snapshot hook lists.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Default, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct Hooks {
    /// Hooks run (in order) before the snapshot is taken — e.g. quiescing a database.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub before_snapshot: Vec<Hook>,
    /// Hooks run (in order) after the snapshot completes — e.g. resuming the workload.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub after_snapshot: Vec<Hook>,
}

/// One of three hook forms. Externally-tagged: the wire shape is
/// `{ workloadExec: {...} }`, `{ runJob: {...} }`, or `{ httpRequest: {...} }`,
/// and exactly one form is present.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub enum Hook {
    /// `kubectl exec`-style into a matched workload pod/container (the default form).
    WorkloadExec(WorkloadExecHook),
    /// Full `JobSpec` run as a one-shot Job (k8up `PreBackupPod` analog).
    RunJob(Box<RunJobHook>),
    /// Typed POST to a URL for cross-system orchestration.
    HttpRequest(HttpRequestHook),
}

impl Hook {
    /// Stable discriminant string for status/metrics — one of `"WorkloadExec"`,
    /// `"RunJob"`, or `"HttpRequest"`.
    ///
    /// ```
    /// use kopiur_api::snapshot_policy::{Hook, HttpRequestHook};
    ///
    /// let hook = Hook::HttpRequest(HttpRequestHook {
    ///     url: "https://example/notify".into(),
    ///     method: None,
    ///     body: None,
    ///     headers: Vec::new(),
    ///     timeout: None,
    ///     continue_on_failure: false,
    /// });
    /// assert_eq!(hook.kind_str(), "HttpRequest");
    /// ```
    pub fn kind_str(&self) -> &'static str {
        match self {
            Hook::WorkloadExec(_) => "WorkloadExec",
            Hook::RunJob(_) => "RunJob",
            Hook::HttpRequest(_) => "HttpRequest",
        }
    }
}

/// `kubectl exec`-style hook into a matched workload pod/container.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct WorkloadExecHook {
    /// Selects the workload pod/container to exec into (flattened onto the hook).
    #[serde(flatten)]
    pub selector: PodSelector,
    /// Command + args to run inside the selected container.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub command: Vec<String>,
    /// Max time to wait for the command (Go duration string, e.g. `2m`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub timeout: Option<String>,
    /// If `true`, a failed hook does not abort the backup (default: abort).
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub continue_on_failure: bool,
}

/// A hook that materializes a full one-shot Job (k8up `PreBackupPod` analog).
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct RunJobHook {
    /// The full Kubernetes `JobSpec` to run.
    #[schemars(schema_with = "crate::schema::preserve_unknown_object")]
    pub job_spec: JobSpec,
    /// Max time to wait for the Job to complete (Go duration string).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub timeout: Option<String>,
    /// If `true`, a failed Job does not abort the backup (default: abort).
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub continue_on_failure: bool,
}

/// One HTTP header sent with an `httpRequest` hook.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Eq, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct HttpHeader {
    /// Header name (case-insensitive; RFC 7230 token, e.g. `Content-Type`).
    pub name: String,
    /// Header value.
    pub value: String,
}

/// A hook that issues an HTTP request for cross-system orchestration.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Eq, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct HttpRequestHook {
    /// Target URL to call.
    pub url: String,
    /// HTTP method (default `POST`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub method: Option<String>,
    /// Optional request body.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub body: Option<String>,
    /// Additional request headers (e.g. `Content-Type: application/json`).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub headers: Vec<HttpHeader>,
    /// Max time to wait for the response (Go duration string).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub timeout: Option<String>,
    /// If `true`, a failed request does not abort the backup (default: abort).
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub continue_on_failure: bool,
}

/// Observed state of a `SnapshotPolicy`.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Default, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct SnapshotPolicyStatus {
    /// `metadata.generation` last reconciled, for staleness detection.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub observed_generation: Option<i64>,
    /// What would be passed to kopia — pinned at admission.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub resolved: Option<ResolvedPolicy>,
    /// Summary of GFS retention pruning against this config's `Snapshot` CRs.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub retention: Option<RetentionSummary>,
    /// Summary of automatic adoption of discovered snapshots into this recipe.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub adoption: Option<AdoptionSummary>,
    /// RFC3339 timestamp of the most recent successful child `Snapshot` from this recipe.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_successful_snapshot: Option<String>,
    /// RFC3339 timestamp of the most recent successful verification (any tier).
    ///
    /// Verification runs once per (repository x source) cell: a
    /// `spec.repositories` fan-out adds the repository dimension, and a
    /// `pvcSelector` source adds one cell per matched PVC (each has its own
    /// kopia source path, so each needs its own verification).
    ///
    /// * one repository AND a non-selector source (`pvc`/`nfs`): stamped
    ///   directly by the verify mover, exactly as before;
    /// * otherwise — a `spec.repositories` fan-out, or ANY `pvcSelector` source
    ///   (including one currently matching a single PVC): computed by the
    ///   controller as the MINIMUM across the CURRENT cells ("everything is
    ///   verified as of T"), and absent until EVERY current cell has verified at
    ///   least once — a partially verified policy must not display a reassuring
    ///   timestamp.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_verified: Option<String>,
    /// Per-repository verification records for a multi-repository policy
    /// (#368): one entry per CURRENT `spec.repositories` member, maintained by
    /// the controller (single writer — entries for repositories no longer in
    /// the spec are pruned). Empty (elided) for the single-repo shape, whose
    /// wire stays byte-identical.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub verification: Vec<RepoVerification>,
    /// Internal write channel for per-cell verification: RFC3339 markers keyed
    /// by the (repository x source) cell a verify run covered.
    ///
    /// Key shapes, where the repository segment is the normalized repository
    /// key ([`repo_key`](crate::common::repo_key)) and the member segment is a
    /// stable 12-hex tag over the matched PVC's derived kopia source path:
    ///
    /// * `<repository>` — a `spec.repositories` fan-out with a single source;
    /// * `<repository>#<member>` — a fan-out over both dimensions;
    /// * `#<member>` — one repository, a `pvcSelector` source (the repository
    ///   segment is empty).
    ///
    /// `#` is the separator because a repository key cannot contain one.
    ///
    /// Each verify mover merge-patches ONLY its own key — a JSON merge patch
    /// merges map keys, so concurrent cells can never clobber one another (a
    /// Vec would be replaced wholesale). The controller folds these into
    /// `verification` and `lastVerified` on its next pass and prunes keys whose
    /// repository or matched PVC is gone. Not written when the policy targets
    /// one repository with a non-selector source, whose wire stays
    /// byte-identical; a `pvcSelector` source always uses this map, even while
    /// it matches a single PVC.
    #[serde(default, skip_serializing_if = "std::collections::BTreeMap::is_empty")]
    pub verification_stamps: std::collections::BTreeMap<String, String>,
    /// Human-readable summary of the policy's repository target(s) for the
    /// `Repositories` print column: the comma-joined repository names (the one
    /// name for the single-repo shape), capped near a kubectl column width
    /// with a `+N` overflow marker. Written by the controller.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub repository_summary: Option<String>,
    /// State of this recipe's persistent mover-cache PVCs.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cache: Option<PolicyCacheStatus>,
    /// Standard Kubernetes conditions (e.g. `RepositoryReachable`, `GroupSnapshotSupported`).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub conditions: Vec<Condition>,
}

/// State of a `SnapshotPolicy`'s persistent mover-cache PVCs
/// (`status.cache`).
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Eq, Default, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct PolicyCacheStatus {
    /// The value of the `kopiur.home-operations.com/cache-reset-requested-at`
    /// annotation the controller last acted on: it deleted this recipe's
    /// persistent cache PVCs for that request. A request is honored once, so
    /// the annotation can stay on the object.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reset_request_honored: Option<String>,
}

/// One repository's verification record on a multi-repository policy
/// (`status.verification`). Entry-keyed by the (normalized) repository ref so
/// per-repo verify results never collapse into one flat timestamp.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct RepoVerification {
    /// The repository this record covers, normalized
    /// ([`normalized_repository_ref`](crate::common::normalized_repository_ref))
    /// so it re-resolves from anywhere.
    pub repository: RepositoryRef,
    /// RFC3339 timestamp of the most recent successful verification (any tier)
    /// against THIS repository; absent until its first successful verify.
    ///
    /// When the policy's source is a `pvcSelector`, this is the MINIMUM across
    /// that repository's matched PVCs, and absent until every one of them has
    /// verified — a repository whose volumes are only partly verified must not
    /// look fully verified.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_verified: Option<String>,
}

/// The recipe as kopia would see it, pinned at admission and never re-rendered.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Eq, Default, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct ResolvedPolicy {
    /// The resolved `username@hostname` identity.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub identity: Option<ResolvedIdentity>,
    /// The concrete PVCs + source paths after selector expansion.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub sources: Vec<ResolvedPolicySource>,
    /// Per-repository resolution for a MULTI-repository policy
    /// (`spec.repositories`): one entry per member, each carrying the identity
    /// resolved under THAT repository's `identityDefaults` (the unit of
    /// identity is the `(repository, identity)` pair — N members means N
    /// independent kopia lineages). Empty — and elided from the wire — for the
    /// classic single-repo shape, whose resolution stays in the top-level
    /// `identity`/`sources` fields exactly as before this field existed.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub repositories: Vec<ResolvedPolicyRepository>,
}

/// One member repository's resolution within a multi-repository policy: which
/// repository, and what kopia identity this policy resolves to **under that
/// repository's `identityDefaults`**. Consumed by the admission fork guard as
/// the per-repo baseline (`repo_key` → previously-resolved identity), so an
/// edit that would re-identify ONE member's lineage is caught even though the
/// other members are unaffected.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Eq, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct ResolvedPolicyRepository {
    /// The member repository this entry resolves for (by value, as listed in
    /// `spec.repositories`).
    pub repository: RepositoryRef,
    /// The `username@hostname` identity resolved under this repository's
    /// `identityDefaults`; absent when it could not be resolved (the guard
    /// treats an absent baseline as "no baseline" and degrades to allow for
    /// that member only).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub identity: Option<ResolvedIdentity>,
}

/// One resolved source — a concrete PVC and the path kopia records for it.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Eq, Default, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct ResolvedPolicySource {
    /// `namespace/name` of the PVC, as kopia sees it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pvc: Option<String>,
    /// The source path kopia records for this PVC.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source_path: Option<String>,
}

/// Summary of the most recent GFS retention prune for a `SnapshotPolicy`.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Eq, Default, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct RetentionSummary {
    /// CRs currently inside the GFS window.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub active_snapshot_count: Option<i64>,
    /// RFC3339 timestamp of the last prune pass.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_prune_at: Option<String>,
    /// Number of `Snapshot` CRs deleted by the last prune pass.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_prune_deleted: Option<i64>,
}

/// Summary of the most recent automatic adoption pass for a `SnapshotPolicy` —
/// discovered snapshots whose resolved identity matched this recipe and were
/// re-attached (see `Origin::Adopted`), plus an on-demand re-scan request/ack
/// pair mirroring the repository-level `catalog-scan-requested-at` annotation
/// contract.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Eq, Default, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct AdoptionSummary {
    /// RFC3339 timestamp of the last adoption pass that adopted at least one snapshot.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_adoption_at: Option<String>,
    /// Number of discovered `Snapshot` CRs adopted by the last adoption pass.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_adopted_count: Option<u32>,
    /// Running total of `Snapshot` CRs ever adopted into this recipe.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub total_adopted: Option<u64>,
    /// Identity-matching discovered snapshots the last adoption pass left
    /// discovered because `spec.retention` would prune them immediately under
    /// the effective `deletionPolicy` (`Retain`/`Orphan` — a CR-only prune that
    /// would re-discover and re-adopt forever). `0`/absent when nothing was
    /// withheld. See the `AdoptionSkippedByRetention` event for the levers.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub skipped_by_retention: Option<u32>,
    /// Discovered snapshots whose kopia identity matched this policy at the most
    /// recent adoption pass, counted BEFORE the own-id and retention filters —
    /// so it reads "history relevant to me exists in the catalog", independent
    /// of whether that pass adopted anything. A multi-repository policy SUMS
    /// this across the ready repositories of the pass. `0` together with
    /// `lastScanUnmatched: 0` means the catalog was empty at that pass; absent
    /// means no adoption pass has run yet. Neutral inventory, not a verdict:
    /// `0` matched beside a non-zero `lastScanUnmatched` is the ordinary shape
    /// of a new policy on a shared repository, and is also what a
    /// post-disaster-recovery identity mismatch looks like — compare
    /// `status.resolved.identity` with the pre-disaster configuration to tell
    /// them apart.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_scan_matched: Option<u32>,
    /// Discovered snapshots the most recent adoption pass saw that did NOT match
    /// this policy's identity (other policies' or other clusters' history in a
    /// shared repository). Same counting rules as `lastScanMatched`: pre-filter,
    /// summed across a multi-repository policy's ready repositories, `0`/`0`
    /// for an empty catalog, absent when no pass has run.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_scan_unmatched: Option<u32>,
    /// RFC3339 token echoing an in-flight on-demand adoption scan request for
    /// this policy's identity; cleared once honored.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub scan_requested_at: Option<String>,
    /// The resolved kopia identity the requested scan was scoped to, pinned at
    /// request time so a later identity-changing edit can't retarget an
    /// in-flight scan.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub scan_requested_identity: Option<String>,
}

mod overlap_identities;
pub use overlap_identities::{expand_per_source, pinned_identities_for};
#[cfg(test)]
mod tests;
