//! Labels and annotations the controller stamps on the objects it owns
//! (mover Jobs, work-spec ConfigMaps, the webhook TLS Secret) and the
//! request/trigger annotations it reads back.

// Sibling constants, in scope for intra-doc links only.
#[cfg(doc)]
use super::*;

/// Standard component label. `maintenance` marks the mover Jobs the `Maintenance`
/// reconciler spawns, so it can enforce single-flight (at most one maintenance
/// Job per repository at a time, G3) via a label selector.
pub const COMPONENT_LABEL: &str = "app.kubernetes.io/component";
/// `COMPONENT_LABEL` value for maintenance mover Jobs.
pub const MAINTENANCE_COMPONENT: &str = "maintenance";
/// Label tying a maintenance Job back to its owning `Maintenance` CR (the
/// single-flight selector is `COMPONENT_LABEL`=maintenance + this = CR name).
pub const MAINTENANCE_INSTANCE_LABEL: &str = "kopiur.home-operations.com/maintenance";
/// Annotation on a maintenance Job recording the scheduled slot it runs (RFC3339;
/// not a valid *label* value because of the colons). Mirrors the upstream
/// `batch.kubernetes.io/cronjob-scheduled-timestamp` (G9).
pub const MAINTENANCE_SLOT_ANNOTATION: &str = "kopiur.home-operations.com/maintenance-slot";

/// `COMPONENT_LABEL` value for verification mover Jobs (ADR-0005 §4).
pub const VERIFY_COMPONENT: &str = "verify";
/// Label tying a verification Job back to its owning `SnapshotPolicy` (single-flight
/// selector: `COMPONENT_LABEL`=verify + this = policy name).
pub const VERIFY_INSTANCE_LABEL: &str = "kopiur.home-operations.com/verify";
/// Annotation on a verification Job recording the scheduled slot it runs (RFC3339).
pub const VERIFY_SLOT_ANNOTATION: &str = "kopiur.home-operations.com/verify-slot";
/// Label tying a verification Job to the ONE repository it verifies (#368
/// multi-repo fan-out). Value: the stable 6-hex repo tag
/// ([`crate::naming::repo_tag6`]) over the normalized repo key — label-safe
/// where the raw `Kind/ns/name` key (slashes) is not. Scopes the single-flight
/// selector per (policy, repository), so a multi-repo policy's N per-repo
/// verify Jobs run concurrently while each repository still gets at most one.
/// Stamped on every verify Job; single-repo single-flight deliberately keeps
/// selecting on [`VERIFY_INSTANCE_LABEL`] alone so in-flight Jobs from an
/// older operator (which lack this label) still hold the gate across an
/// upgrade.
pub const VERIFY_REPO_LABEL: &str = "kopiur.home-operations.com/verify-repo";

/// Label tying a verification Job to the ONE selector-expanded member (one
/// matched PVC's derived kopia source path) it verifies (#456 fan-out). Value:
/// the stable 12-hex member tag ([`crate::verification::member_tag`]) over that
/// DERIVED source path — label-safe where the raw `/pvc/<name>` path (slashes)
/// is not.
///
/// Stamped on every member of a `pvcSelector` policy — including a selector
/// that currently matches exactly ONE PVC, which is deliberately NOT collapsed
/// to the flat shape (see [`crate::verification::VerifyMember::member_tag`]).
/// Absent only for a non-selector source (`pvc:`/`nfs:`), whose Job names,
/// labels and status stamps therefore stay byte-identical to every prior
/// operator.
///
/// Deliberately **not** part of the single-flight LIST selector. An in-flight
/// verify Job minted by an OLDER operator carries neither this label nor
/// [`VERIFY_REPO_LABEL`], so narrowing the LIST by it would stop seeing that
/// Job and spawn N fresh ones beside it — for the deep tier, N+1 concurrent
/// scratch restores. The gate therefore LISTs without it and filters
/// client-side (`verification::job_blocks_cell`), where an unlabelled
/// non-terminal Job still holds every cell's slot.
pub const VERIFY_MEMBER_LABEL: &str = "kopiur.home-operations.com/verify-member";

/// `COMPONENT_LABEL` value for replication mover Jobs (ADR-0005 §13(d)).
pub const REPLICATION_COMPONENT: &str = "replication";
/// Label tying a replication Job back to its owning `RepositoryReplication`
/// (single-flight selector: [`COMPONENT_LABEL`] + this = CR name). Defined in
/// `kopiur-api` because `kubectl kopiur replication run` prints the same
/// selector when a requested run fails — one label, one definition.
pub const REPLICATION_INSTANCE_LABEL: &str = kopiur_api::consts::REPLICATION_LABEL;
/// Annotation on a replication Job recording the scheduled slot it runs (RFC3339).
pub const REPLICATION_SLOT_ANNOTATION: &str = "kopiur.home-operations.com/replication-slot";

/// Annotation on a bootstrap Job recording the `Repository` generation it was
/// launched FOR. The terminal-Job recycle gate compares it against the live
/// generation: a spec edit makes any lingering terminal Job stale and recycles
/// it immediately — phase-independent, so a user fixing a terminally-`Failed`
/// repository's config re-bootstraps at once instead of waiting out the failed
/// Job's TTL. Comparing the JOB's stamp (not `status.observedGeneration`) is
/// what makes this livelock-free: the freshly-launched Job carries the current
/// generation, so its own result is always consumed, never recycled.
pub const BOOTSTRAP_GENERATION_ANNOTATION: &str = "kopiur.home-operations.com/bootstrap-generation";

/// Annotation on a bootstrap Job recording the password Secret's
/// `resourceVersion` as read just before the Job was created. A successful
/// result copies it to `status.resolvedCredentialVersion` (issue #798), so the
/// status records the Secret a mover connect proved, not only an in-process one.
///
/// Read BEFORE the Job exists, so it is never newer than what the Job's pod
/// loaded through `envFrom`; a Secret edited between this read and the pod's
/// start means the pod loaded a later revision than the one recorded.
pub const BOOTSTRAP_CREDENTIAL_VERSION_ANNOTATION: &str =
    "kopiur.home-operations.com/bootstrap-credential-version";

/// Annotation on the bootstrap Job of a repository behind a kopia server, recording a
/// hash of the CA bundle it trusts. A Job that failed with another bundle than the one
/// there now says nothing any more.
pub const BOOTSTRAP_CA_BUNDLE_HASH_ANNOTATION: &str =
    "kopiur.home-operations.com/bootstrap-ca-bundle-hash";

/// `COMPONENT_LABEL` value for snapshot-replication (logical, `kopia snapshot
/// migrate`) mover Jobs (issue #368).
pub const SNAPSHOT_REPLICATION_COMPONENT: &str = "snapshot-replication";
/// Label tying a snapshot-replication Job back to its owning
/// `SnapshotReplication` (single-flight selector: [`COMPONENT_LABEL`] +
/// this = CR name). Deliberately the SAME label the replication mover stamps on
/// copy `Snapshot` CRs ([`kopiur_api::consts::SNAPSHOT_REPLICATION_LABEL`]) —
/// one label, one meaning: "belongs to this SnapshotReplication". The
/// component label disambiguates Jobs from copy CRs where it matters.
pub const SNAPSHOT_REPLICATION_INSTANCE_LABEL: &str =
    kopiur_api::consts::SNAPSHOT_REPLICATION_LABEL;
/// Annotation on a snapshot-replication Job recording the scheduled slot it
/// runs (RFC3339; not a valid *label* value because of the colons).
pub const SNAPSHOT_REPLICATION_SLOT_ANNOTATION: &str =
    "kopiur.home-operations.com/snapshot-replication-slot";

/// Annotation on a replication mover Job recording WHAT asked for the run —
/// `cron` (a scheduled slot) or `manual` (a `run-requested` annotation). It is
/// the only place the run's trigger survives once the Job is the sole record
/// of it, and it is what lets `kopiur_replication_runs_total` attribute an
/// outcome without re-reading the CR. A Job written by an older kopiur carries
/// none and is attributed to `cron` — that build had no manual path.
pub const RUN_TRIGGER_ANNOTATION: &str = "kopiur.home-operations.com/run-trigger";
/// Annotation stamped on a TERMINAL replication mover Job once its outcome has
/// been counted into `kopiur_replication_runs_total` (value: the outcome).
/// The durable "already counted" marker: the reconcile's Job-outcome arms are
/// reached zero-to-many times per run, so exactly-once counting needs a marker
/// on the run itself. It rides the Job, so it self-cleans with the Job's TTL
/// and survives an operator restart.
pub const RUN_COUNTED_ANNOTATION: &str = "kopiur.home-operations.com/run-counted";
/// Annotation stamped on a TERMINAL maintenance mover Job once its outcome has
/// been folded into `Maintenance.status.{quick,full}.{lastOutcome,
/// consecutiveFailures}` (value: the verdict, `Succeeded`/`Failed`). The
/// durable "already folded" marker that keeps one Job from bumping the failure
/// streak on every requeue until its TTL reaps it (#871). It rides the Job, so
/// it self-cleans with the Job and survives an operator restart.
pub const RUN_OUTCOME_RECORDED_ANNOTATION: &str = "kopiur.home-operations.com/run-outcome-recorded";

/// Annotation on the kopia-server Deployment's POD TEMPLATE carrying a short
/// hash of the serialized `ServerWorkSpec`. The server reads its spec from a
/// mounted ConfigMap, and a ConfigMap content change alone never restarts a
/// running pod — so any server-spec change (a rotated `tls.caBundleRef` CA, a
/// new port/auth mode) must move this annotation to roll the Deployment.
pub const SERVER_SPEC_HASH_ANNOTATION: &str = "kopiur.home-operations.com/server-spec-hash";

/// Annotation a `Snapshot` stamps (RFC3339) on its repository when a backup fails,
/// requesting an immediate connectivity re-probe. Honored once via
/// `status.lastReverifyAt`; rate-limited so a wave of failures forces one re-probe.
pub const REVERIFY_REQUESTED_ANNOTATION: &str = "kopiur.home-operations.com/reverify-requested-at";

// The on-demand catalog-scan request annotation moved to `kopiur_api::consts`
// so the CLI/web UI can stamp it without depending on the controller. Honored
// once via `status.catalog.scanRequestHonored` — see
// [`crate::catalog::scan_requested_due`].
pub use kopiur_api::consts::CATALOG_SCAN_REQUESTED_ANNOTATION;

/// INTERNAL, test-only annotation on a `Repository`/`ClusterRepository`: shrink
/// the bootstrap mover's catalog materialization window below
/// `MAX_RETURNED_SNAPSHOTS` (issue #476's e2e guard needs a capped window
/// without seeding 1,000+ real snapshots). It can only SHRINK the window — any
/// value outside `1..=MAX_RETURNED_SNAPSHOTS`, or unparseable, is ignored — so
/// setting it can never enlarge the result `ConfigMap`. Undocumented on purpose.
pub const INTERNAL_CATALOG_WINDOW_ANNOTATION: &str =
    "kopiur.home-operations.com/internal-catalog-window";

/// Annotation the controller stamps on the self-managed webhook TLS Secret
/// recording the serving leaf's `notAfter` as a Unix timestamp (seconds). Read
/// back to decide leaf rotation without parsing the certificate
/// ([`crate::webhook_tls`]).
pub const WEBHOOK_CERT_NOT_AFTER_ANNOTATION: &str =
    "kopiur.home-operations.com/webhook-cert-not-after";
