//! The in-cluster MinIO (S3) instances: credentials, images, buckets, and the
//! private-CA TLS instance.

use super::secrets::{
    BUCKET_REPL_APPLY_ORDER_DST, BUCKET_REPL_APPLY_ORDER_SRC, S3_REPL_DST_BUCKET,
    S3_REPL_SRC_BUCKET,
};

// --- MinIO (S3) ----------------------------------------------------------------
/// MinIO root user / S3 access key.
pub const MINIO_USER: &str = "minioadmin";
/// MinIO root password / S3 secret key.
pub const MINIO_PASS: &str = "minioadmin123";
/// In-cluster S3 endpoint the Repository/ClusterRepository point at (plain HTTP
/// via the backend's `tls.disableTls`).
pub const MINIO_ENDPOINT: &str = "minio.kopiur-e2e.svc.cluster.local:9000";
/// Container image for MinIO (preloaded into the node by `e2e-cluster-up`).
///
/// **The `pgsty` community fork on Docker Hub, pinned by tag AND digest.**
/// Upstream MinIO has now pulled its public images twice: first from Docker Hub
/// (`docker.io/minio/minio` 404s), then from quay.io (`quay.io/minio/*` answers
/// 401 to anonymous pulls since 2026-09-24). Each time it took out every
/// S3-backed e2e shard at once, and only after a 420s readiness timeout per
/// attempt, because the preload helper is best-effort and the pods fall back to
/// an in-cluster pull that also fails. `pgsty/minio` is a drop-in rebuild (same
/// `minio` entrypoint, `/usr/bin/sh` present); the digest pins the exact bytes
/// so a re-tag on a third-party repo cannot change what the suite runs.
///
/// Keep in lockstep with the `preload` lines in `crates/e2e/mise.toml`.
pub const MINIO_IMAGE: &str = "docker.io/pgsty/minio:RELEASE.2026-08-04T00-00-00Z@sha256:b6bfe7239bfc83fb90d31612d9704d86039dd714f7904b3f1ad68f211e602372";
/// Container image for the `mc` client used to create buckets. Same registry and
/// pinning rationale as [`MINIO_IMAGE`].
pub const MC_IMAGE: &str = "docker.io/pgsty/mc:RELEASE.2026-09-13T00-00-00Z@sha256:aa5cc1401b3e1ab482d215d5717e9e69b4f14970a3656f330ed20a549fe19020";
/// Buckets the bucket-creator Pod ensures (idempotent `mc mb --ignore-existing`).
pub const BUCKETS: &[&str] = &[
    "kopiur",
    // kubectl-kopiur plugin e2e (crates/e2e/tests/cli/).
    "kopiur-cli",
    // `migrate volsync` fork-kopia adoption: a foreign-seeded repository the
    // translated Repository adopts in place (crates/e2e/tests/cli/).
    "kopiur-vsk",
    "kopiur-guard",
    // Cluster-scoped safe-create guard: initialized once, then a wrong-password
    // ClusterRepository must NOT recreate over it.
    "kopiur-crepo-guard",
    // #232: a ClusterRepository whose secret refs carry NO namespace — they must
    // default to the operator's namespace instead of hard-erroring the reconcile.
    "kopiur-crepo-defaultns",
    // #231: MaintenanceConfigured must be re-evaluated at steady state (and the
    // managed Maintenance re-applied), not frozen at whatever the bootstrap wrote.
    "kopiur-crepo-maintcond",
    "kopiur-maint",
    "kopiur-xns-crepo",
    "kopiur-xns-repo",
    // Credential-projection scenarios: backup on/off, restore, maintenance, the
    // stable-name no-accumulation guard (#231), and the per-run copy-reclaim guard
    // (#240).
    "kopiur-proj-crepo",
    "kopiur-proj-off",
    "kopiur-proj-restore",
    // #830: a once-Ready repository parked terminal `Failed` by an out-of-band
    // backend fault, recovered by a fresh `reverify-requested-at` token alone.
    "kopiur-reverify-retry",
    "kopiur-proj-maint",
    "kopiur-proj-stable",
    // A browse session reads through the operator's copy, which goes with it.
    "kopiur-proj-browse",
    // #893: with projection off, a browse session loads the same-named Secret
    // the user placed in the namespace, as that namespace's backups do.
    "kopiur-proj-selfmgd",
    // #255: the SnapshotPolicy is deleted BEFORE its Snapshot, so the delete Job must
    // re-project credentials against the opt-in pinned at run time.
    "kopiur-proj-orphan",
    // #812: a populator Restore's copy is reclaimed between claims.
    "kopiur-proj-pop",
    "kopiur-leak-crepo",
    // Backed-via-rclone repository (rclone `s3` remote pointing at this MinIO).
    "kopiur-rclone",
    // Repository for the NFS-*source* scenario (the source is NFS; the repo is S3).
    "kopiur-nfssrc",
    // kopia web-UI server scenario (crates/e2e/tests/lifecycle/): an S3-backed
    // Repository with `spec.server` whose embedded UI is GETted via the apiserver
    // Service proxy.
    "kopiur-server-ui",
    // Read-only web-UI server scenario (crates/e2e/tests/lifecycle/,
    // `server_read_only_ui_connects_read_only`): a distinct bucket so the
    // read-only and read-write server fixtures don't collide.
    "kopiur-server-ui-ro",
    // #416: ClusterRepository web-UI server with SPLIT password/backend Secrets
    // and `spec.server.namespace` set to a fresh namespace — proves the operator
    // mirrors EACH credential Secret next to the server and mints the mover SA
    // there (crates/e2e/tests/lifecycle/).
    "kopiur-crepo-server",
    // Foreign-repo import scenarios (crates/e2e/tests/import/): repositories +
    // snapshots created by RAW kopia (the seeder pod), then adopted by kopiur.
    "kopiur-import",
    "kopiur-import-retain",
    "kopiur-import-refresh",
    "kopiur-import-crepo",
    // TTL-rerun regression (crates/e2e/tests/ttl_rerun/): a foreign-owned
    // repository whose Maintenance must yield (and stay quiet after the yield
    // Job self-reaps).
    "kopiur-ttl-maint",
    // Workload identity (crates/e2e/tests/workload_identity.rs): the ONE bucket
    // with an anonymous read-write policy, so a Repository with NO static keys
    // (`auth.workloadIdentity`) round-trips through kopia's ambient credential
    // chain — the empty `--access-key=` flags resolve to anonymous in kind.
    WI_BUCKET,
    // Backend health probe (crates/e2e/tests/health_probe/): a dedicated bucket
    // that the test WIPES out-of-band after the Repository is Ready, to prove the
    // opt-in probe raises RepositoryVanished without recreating. Isolated so the
    // wipe can't clobber another scenario's repository.
    "kopiur-health-probe",
    // #273 bootstrap-Job churn guards (crates/e2e/tests/health_probe/). One bucket
    // per kind so the `Repository` and `ClusterRepository` guards never share a kopia
    // repository — and so neither can be clobbered by the wipe scenario above, whose
    // in-binary ordering is not guaranteed.
    BUCKET_PROBE_CHURN_REPO,
    BUCKET_PROBE_CHURN_CREPO,
    // Deadline-kill scenarios (crates/e2e/tests/bootstrap_deadline.rs, #413/#414/#415):
    // one bucket per scenario — A re-bootstraps a Ready repository under an impossible
    // 1s deadline; B is born under it and must never share A's kopia repository.
    "kopiur-bootstrap-deadline-a",
    "kopiur-bootstrap-deadline-b",
    // RepositoryReplication to an S3 destination (crates/e2e/tests/replication/,
    // the #200 regression guard): a filesystem source mirrors here, so `sync-to`
    // only succeeds if the destination backend's OWN S3 credentials are injected.
    "kopiur-repl-dst",
    // S3→S3 isolation scenario: each bucket is writable by exactly one scoped
    // MinIO user, so a passing replication proves the destination creds are used.
    S3_REPL_SRC_BUCKET,
    S3_REPL_DST_BUCKET,
    // #677 apply-order scenario (replication.rs): a replication applied before its
    // ClusterRepository. Its OWN buckets: kopia refuses `repository create` in a
    // bucket that already holds objects, so sharing (even under a prefix) the
    // S3→S3 scenario's bucket-root repository broke that scenario's bootstrap.
    BUCKET_REPL_APPLY_ORDER_SRC,
    BUCKET_REPL_APPLY_ORDER_DST,
    // Multi-cluster shared-repository scenarios (M7a, crates/e2e/tests/multi_cluster/):
    // one isolated bucket per scenario so identity/catalog/lease state from one
    // scenario can never leak into another's counts/assertions.
    "kopiur-mc-a",
    "kopiur-mc-b",
    "kopiur-mc-c",
    "kopiur-mc-d1",
    "kopiur-mc-d2",
    "kopiur-mc-e",
    "kopiur-mc-f",
    // #476 stale-discovered-row expiry past a capped catalog window
    // (crates/e2e/tests/catalog_window.rs): its own bucket so the peer seeder's
    // snapshot counts are exact.
    "kopiur-catalog-window",
    // ClusterRepository cross-namespace adoption (M8, crates/e2e/tests/adoption/,
    // `cluster_repository_adoption_cross_namespace`): a foreign-seeded snapshot whose
    // identity hostname places its discovered row in the WORKLOAD namespace while the
    // adopting SnapshotPolicy lives in the OPERATOR namespace — the cluster-wide-LIST
    // adoption guard.
    "kopiur-adopt-crepo",
    // Retain-policy adoption convergence (crates/e2e/tests/adoption/,
    // `retain_policy_adoption_converges_without_job_churn`): a Retain +
    // keepLatest:1 policy over pre-seeded foreign history must adopt ONLY the
    // GFS-kept snapshot and then go quiet — no discovery-Job churn, no
    // discovered-row create/delete loop (the adopt/prune/rediscover livelock).
    "kopiur-adopt-retain",
    // Repository circuit breaker (#345, crates/e2e/tests/repo_breaker/): one
    // bucket per repository so the Degrade-mode breaker arc and the Alert-mode
    // opt-out ride the same MinIO outage (a broken Service selector) without
    // sharing a kopia repository with each other or any other scenario.
    BUCKET_BREAKER_REPO,
    BUCKET_BREAKER_ALERT,
    // Deliberate re-initialize after a wipe (#435, crates/e2e/tests/health_probe/,
    // `degrade_mode_wipe_escalates_to_reinitialize_blocked_and_ack_recreates`): the
    // scenario EMPTIES this bucket mid-test and then lets the ack re-create a
    // repository in it, so it must be isolated from every other scenario.
    BUCKET_REINIT_ACK,
];

/// The anonymous-policy bucket for the workload-identity scenario (see
/// [`BUCKETS`]); `mc anonymous set public` is applied to exactly this bucket.
pub const WI_BUCKET: &str = "kopiur-wi";

// --- TLS MinIO (private-CA `tls.caBundleRef` e2e, PR #364) ----------------------
// A SECOND MinIO instance serving HTTPS with a leaf cert minted at test runtime
// from a throwaway private CA (rcgen). A Repository pointing here can only
// bootstrap if the controller resolves `backend.s3.tls.caBundleRef`, inlines the
// CA PEM into the mover work spec, and kopia gets `--root-ca-pem-base64` — the
// regression guard for the accepted-but-ignored field. Its bucket is created by
// a dedicated `mc` pod ([`crate::builders::mc_tls_bucket_pod`]), NOT by
// [`BUCKETS`]: that list targets the PLAIN `minio` instance's storage.
/// In-cluster HTTPS S3 endpoint of the TLS MinIO (bare host:port — the S3
/// `endpoint` field takes no scheme). Must match a DNS SAN of the leaf cert.
pub const MINIO_TLS_ENDPOINT: &str = "minio-tls.kopiur-e2e.svc.cluster.local:9000";
/// Secret holding the TLS MinIO's serving material. The key names are MinIO's
/// REQUIRED `--certs-dir` file names, verbatim.
pub const SECRET_MINIO_TLS_CERTS: &str = "minio-tls-certs";
/// Leaf certificate key inside [`SECRET_MINIO_TLS_CERTS`] (MinIO's fixed name).
pub const KEY_MINIO_TLS_PUBLIC: &str = "public.crt";
/// Leaf private-key key inside [`SECRET_MINIO_TLS_CERTS`] (MinIO's fixed name).
pub const KEY_MINIO_TLS_PRIVATE: &str = "private.key";
/// ConfigMap carrying the private CA PEM. Lives in the namespace of the
/// scenario's `Repository` CR ([`OPERATOR_NS`](super::OPERATOR_NS)) — the controller resolves a
/// namespaced Repository's `caBundleRef` from the repository's OWN namespace.
pub const CM_MINIO_CA: &str = "minio-ca";
/// The CA-PEM key inside [`CM_MINIO_CA`]. Matches the controller's default for
/// an omitted `caBundleRef.key` — the scenario omits `key` to exercise it.
pub const KEY_MINIO_CA: &str = "ca.crt";
/// Bucket on the TLS MinIO instance for the private-CA lifecycle scenario.
pub const MINIO_TLS_BUCKET: &str = "kopiur-tls-ca";

/// Bucket for the `Repository` arm of the #273 bootstrap-Job churn guard.
pub const BUCKET_PROBE_CHURN_REPO: &str = "kopiur-probe-churn-repo";
/// Bucket for the `ClusterRepository` arm of the #273 bootstrap-Job churn guard.
pub const BUCKET_PROBE_CHURN_CREPO: &str = "kopiur-probe-churn-crepo";
/// Bucket for the circuit-breaker (`onFailure: Degrade`) arc of the #345 e2e
/// (crates/e2e/tests/repo_breaker/).
pub const BUCKET_BREAKER_REPO: &str = "kopiur-breaker-repo";
/// Bucket for the Alert-mode opt-out repository riding the same outage window
/// in crates/e2e/tests/repo_breaker/.
pub const BUCKET_BREAKER_ALERT: &str = "kopiur-breaker-alert";
/// Bucket for the #435 deliberate-re-initialize scenario: wiped mid-test, then
/// re-created by an acknowledged re-initialize.
pub const BUCKET_REINIT_ACK: &str = "kopiur-reinit-ack";
