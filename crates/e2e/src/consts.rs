//! Single source of truth for every e2e name, fixture value, and env-knob.
//!
//! Honors the project's centralize-env-and-config rule: the harness, the Rust
//! `World`/fixtures, and the test bodies all read these constants instead of
//! re-typing literals. The mise infra tasks own the host-level mirror of these
//! values (cluster name, hostPath layout); where a value crosses that boundary
//! it is documented here so the two stay in lockstep.

/// Namespace the chart-installed operator runs in. The mise `e2e-helm` task
/// installs `--namespace` here (`with` `--create-namespace`).
pub const OPERATOR_NS: &str = "kopiur-e2e";

/// Workload namespace for the cross-namespace scenarios (a Snapshot/bootstrap in a
/// namespace separate from the operator's). Provisioned by `World` (`Need::WorkloadNs`).
pub const WORKLOAD_NS: &str = "kopiur-e2e-xns";

/// The docker container backing the kind cluster's (single) control-plane
/// node: `<cluster>-control-plane`. Crosses the host boundary — the cluster
/// name is `CLUSTER=kopiur-e2e` in `crates/e2e/mise.toml` (`cluster-create`);
/// keep the two in lockstep. Used by the apiserver-flap resilience scenario
/// to kill the kube-apiserver static pod's process from the host.
pub const KIND_CONTROL_PLANE_CONTAINER: &str = "kopiur-e2e-control-plane";

/// Workload namespace for the credential-projection scenarios. Like [`WORKLOAD_NS`]
/// it has a source PVC, but DELIBERATELY no credentials Secret — so a mover there
/// fails without projection and succeeds with it. Provisioned by `Need::ProjectionNs`.
pub const PROJECTION_NS: &str = "kopiur-e2e-proj";

// --- PersistentVolumes (hostPath, statically bound; storageClassName "") -------
// The node-side hostPath directories are seeded by the mise `e2e-node-seed` task;
// these PVs/PVCs (created by `World`) bind to them.

/// hostPath PV over `/kopiur-e2e/repo` (the shared kopia repo dir).
pub const PV_REPO: &str = "kopiur-e2e-repo";
/// hostPath PV over `/kopiur-e2e/src` (known source data), operator namespace.
pub const PV_SRC: &str = "kopiur-e2e-src";
/// hostPath PV over `/kopiur-e2e/src` for the workload namespace (a hostPath PV
/// binds 1:1 to a PVC, so the workload namespace needs its own PV over the same dir).
pub const PV_SRC_XNS: &str = "kopiur-e2e-src-xns";
/// hostPath PV over `/kopiur-e2e/src` for the projection namespace (1:1 PV↔PVC, so
/// it needs its own PV over the same source dir). See [`PROJECTION_NS`].
pub const PV_SRC_PROJ: &str = "kopiur-e2e-src-proj";

// --- Per-scenario isolated repo dirs (ADR-0004/0005 scenarios) -----------------
// The operator mounts a filesystem repo's PVC at `backend.path` AND runs kopia at
// `--path=backend.path`, so the PVC *root* is the kopia repo — a `path` subdir under
// one shared PVC gives NO isolation (every repo collides on the PVC root). The
// ADR-0004/0005 scenarios that need an independent repo (distinct snapshot counts,
// pin-vs-prune, namespace-delete cascade, replication source/dest) therefore each get
// their OWN hostPath dir + PV + PVC, keyed by a short scenario `subpath`. These dirs
// are seeded 0777 by the mise `e2e-node-seed` task (mirrored below) so the 65532
// mover can write the repo into them. Verifier/reader repos reuse the same `subpath`
// to connect to the same dir.
/// Node-side parent under which each scenario's isolated repo dir lives. Seeded by
/// `e2e-node-seed`; per-`subpath` children are created there at 0777.
pub const HOSTPATH_REPOS_ROOT: &str = "/kopiur-e2e/repos";
/// Every scenario repo `subpath` the ADR-0004/0005 e2e file uses (and the verifiers
/// that reuse them). The mise `e2e-node-seed` task creates `HOSTPATH_REPOS_ROOT/<s>`
/// at 0777 for each — keep the two lists in lockstep.
pub const REPO_SUBPATHS: &[&str] = &[
    "stream",
    "stream-fail",
    "moverdefaults",
    "scc-shadow",
    "recmeta",
    "nsdel-orphan",
    "nsdel-delete",
    "pin",
    "pinrestore",
    "populator",
    "populator2",
    "popempty",
    "popempty2",
    "readonly",
    "kstatus",
    "verify",
    "vfydeep",
    "vfyinh",
    "vfygate",
    // #646: quick verify of a 100%-cache-hit snapshot (verification.rs).
    "vfycache",
    "repl-src",
    "repl-dst",
    "repl-s3-src",
    // #380 on-demand run-requested run (replication.rs): its own source AND
    // destination repo, because the scenario asserts that a SECOND run happened
    // — sharing either end with the every-minute scenarios above would let their
    // traffic move `lastReplicated` and make the proof meaningless.
    "repl-run-src",
    "repl-run-dst",
    "projgate",
    "hooks",
    "gfs",
    "errh",
    "colocation",
    "colocation-off",
    "colocation-missing",
    "copymethod",
    "copymethod-csi",
    "copymethod-explicit",
    "copymethod-detach",
    "idxhealth",
    // #258: two scenarios, each needing its OWN kopia repository — the first MUTATES
    // epoch params, so sharing one repo would leak that into the defaults assertion.
    "epochparams",
    "epochparams-default",
    "staging-recover",
    "staging-timeout",
    "staging-override",
    // #346 multi-PVC fan-out + VolumeGroupSnapshot group staging.
    "multipvc-fanout",
    "multipvc-group",
    // #456 verification fan-out (crates/e2e/tests/verification_fanout.rs): the
    // scenario asserts a stamp PER MEMBER and that the flat `lastVerified` is
    // their MIN, so no other scenario's verify traffic may write into this repo.
    "vfyfanout",
    // #443: the populator fan-out scenario needs its own repo so no other
    // scenario's snapshots land under the same identity and confuse a
    // per-member path assertion.
    "populator-fanout",
    // #351 kopia-deduped (Unchanged) runs.
    "unchanged-dedup",
    "unchanged-default",
    "staging-mismatch",
    // Mass-deletion protection scenarios (crates/e2e/tests/mass_deletion.rs). Each
    // needs its OWN kopia repository so snapshot counts (schedule-cascade retain,
    // breaker hold/drain, retention-prune) never leak between scenarios.
    "massdel-cascade",
    "massdel-breaker",
    "massdel-prune",
    // M5b batch-dispatcher scenarios (mass_deletion.rs scenarios 5-8): batch-of-1
    // unification, no-overlap concurrency, throttle cap, and outage retry (the
    // outage one flips its repo dir read-only at runtime, so it MUST be isolated).
    "massdel-single",
    "massdel-nooverlap",
    "massdel-throttle",
    "massdel-outage",
    // #477: a raised spec.concurrency.maxConcurrentDeleteJobs lets batches overlap.
    "massdel-cap2",
    // Final-review flagship counterexample (mass_deletion.rs scenario 9): a held
    // external wave must not be swept into a concurrent breaker-exempt prune's batch.
    "massdel-heldprune",
    // #582: a Persistent moverDefaults.cache gives snapdel Jobs a warm cache PVC.
    "massdel-cache",
    // Policy-cascade + adoption scenarios (feat/policy-cascade-adoption, M8). Each
    // needs its OWN kopia repository so adoption/retention/cascade counts never leak
    // between scenarios. adoption.rs: the #210 adopt-then-prune acceptance test
    // (`adopt-prune`) and the adoption opt-out (`adopt-ignore`); mass_deletion.rs
    // scenarios 10-12: policy-cascade retain (`polcasc-retain`), breaker-gated opt-in
    // delete (`polcasc-delete`), and simultaneous schedule+policy delete (`polcasc-simul`).
    "adopt-prune",
    "adopt-ignore",
    // The "stay quiet" regression guard (adoption.rs:
    // `foreign_history_policy_stays_quiet_and_adopts_nothing`): a retired policy's
    // history sits as discovered rows while a NEW, zero-history policy of a
    // different identity reconciles beside it. It asserts an ABSENCE (no warning
    // event, no adoption) across a settle window, so any foreign traffic in the
    // same kopia repo would make the proof meaningless — it needs its own repo.
    "adopt-quiet",
    "polcasc-retain",
    "polcasc-delete",
    "polcasc-simul",
    // Phase-3 recorded-identity restore (restore.rs::restore_inherits_recorded_identity):
    // the whole repo runs at uid/gid 3001 (bootstrap AND backup — kopia's 0600 control
    // files must share one owner), so it cannot share the restore shard's 65532 seed repo.
    "recrestore",
    // #689 partial in-place restore (restore.rs::
    // partial_in_place_restore_brings_back_only_the_selected_paths): backs up its
    // OWN mutable live PVC, so its kopia repo must not mix with the shared seed's.
    "partial",
    // #380: the waitTimeout window must open when the restore can first PROCEED
    // (repository Ready), not at the Restore's creation — needs its own repo, created
    // SUSPENDED so it is cold until the scenario releases it.
    "waitanchor",
    // #393: the readiness gate must PARK (no `waitStartedAt`) while the repository
    // referent does not exist. Distinct from `waitanchor`, whose repository
    // pre-exists (suspended): here the `Repository` and the `SnapshotPolicy` are
    // created MID-TEST, so the shard must start with no repository at all.
    "waitref",
    // SnapshotReplication (issue #368, crates/e2e/tests/snapshot_replication.rs):
    // logical fs→fs replication. Each scenario needs its OWN source AND destination
    // kopia repository so copy/prune/idempotency counts never leak between scenarios:
    // full-history + different-password dest (`srepl-src`/`srepl-dst`), coexistence
    // with direct backups at the destination (`srepl-coex-*`), selection + latestOnly
    // + mirrorSource pruning (`srepl-sel-*`), and suspend (`srepl-susp-*`).
    "srepl-src",
    "srepl-dst",
    "srepl-coex-src",
    "srepl-coex-dst",
    "srepl-sel-src",
    "srepl-sel-dst",
    "srepl-susp-src",
    "srepl-susp-dst",
    // #380 on-demand run-requested run (snapshot_replication.rs), isolated for
    // the same reason as `repl-run-*`: the assertion is that `lastReplicated`
    // MOVED, so no other scenario may write into either end.
    "srepl-run-src",
    "srepl-run-dst",
    // SnapshotPolicy multi-repository fan-out (issue #368 Feature B,
    // crates/e2e/tests/multi_repository.rs): every scenario needs TWO isolated
    // repositories (the whole point is per-repo children/manifests), and the
    // scenarios must not share repos with each other so per-repo snapshot
    // counts (fan-out, keepLatest-per-repo, partial-progress, restore
    // selection) never leak between them.
    "mrepo-a",
    "mrepo-b",
    "mrepo-ret-a",
    "mrepo-ret-b",
    "mrepo-down-a",
    "mrepo-down-b",
    "mrepo-rest-a",
    "mrepo-rest-b",
    // #380 `spec.seed` DR drill (crates/e2e/tests/seed.rs). Every one of these
    // is a repository the scenarios read snapshot COUNTS out of, or write into
    // for the first time, so none may be shared with another scenario:
    //   seed-primary   the pre-disaster primary (policy + a real snapshot)
    //   seed-mirror    the RepositoryReplication mirror — the DR survivor, and
    //                  the blob seed's source
    //   seed-blob      the rebuilt repository, blob-seeded from the mirror
    //   seed-mig-src   the migrate-mode source repository (its own history)
    //   seed-mig-dst   the migrate-seeded repository (its own password, and
    //                  `create.enabled: false` — migrate creates it itself)
    //   seed-empty-src an initialized kopia repository holding ZERO snapshots
    //   seed-empty-dst the repository that must never reach Ready behind it
    "seed-primary",
    "seed-mirror",
    "seed-blob",
    "seed-mig-src",
    "seed-mig-dst",
    "seed-empty-src",
    "seed-empty-dst",
    // Per-repository mover-Job concurrency (crates/e2e/tests/concurrency.rs).
    // Every scenario asserts an INVARIANT over the live mover Jobs against ONE
    // repository, so no two may share a repo — a neighbour's mover in the same
    // pool would either break the "never two live" assertion or (worse) fill
    // the cap and make a park look like the gate working when it was not.
    //   conc-cap       maxConcurrentJobs=1, two backups serialized
    //   conc-restore   cap=1 with a restore jumping the queue
    //   conc-uncapped  the no-cap default (the condition must never appear)
    //   conc-env-a/b   two SEPARATE repositories under the cluster-wide backstop
    "conc-cap",
    "conc-counted",
    "conc-restore",
    "conc-uncapped",
    "conc-env-a",
    "conc-env-b",
    // `concurrencyPolicy: Replace` (concurrency.rs scenario 5). Its own repo
    // because it arms the mass-deletion breaker at `threshold: 1` — the most
    // sensitive setting there is — and any other scenario's external Snapshot
    // delete against a shared repository would trip it.
    "conc-replace",
    // The web console e2e (tests/ui.rs). Its own repo: the browse scenarios hold a
    // long-lived session pod open against it, and the authorization scenarios create
    // and delete Snapshots as two different impersonated users.
    "ui",
    // The console e2e's ClusterRepository, over its OWN dir: `/repositories/
    // cluster-repository/{name}` must resolve against a real cluster-scoped
    // object, and sharing the namespaced repository's dir would put two CRs on
    // one kopia repo.
    "ui-cluster",
    // #552 privileged root mover (policy_knobs.rs). Its own dir because a root
    // mover writes root-owned kopia blobs that a 65532 mover sharing the repo
    // could no longer read.
    "privroot",
    // #613 cache budgets (`cache_budgets.rs`): percent budgets reaching kopia, and
    // the Persistent cache PVC growing with `capacity`.
    "cachebudget",
    "cachegrow",
    // #725: a repository whose password lives under a custom Secret key
    // (repository_lifecycle.rs).
    "pwkey",
    // `execution.mode: Central` (central_execution.rs): the central backup, the
    // repository the refusal scenario points its policies at, and the persistent
    // cache scenario.
    "central",
    "central-refuse",
    "central-cache",
    "central-sweep",
    // The life of a Persistent cache PVC after its first run
    // (cache_lifecycle.rs): the scrub of an older release's files, and a
    // reset under a running mover.
    "cachescrub",
    "cachereset",
];
// --- web console (kopiur-ui) roles and bindings ---------------------------------
/// The aggregate human ClusterRole the chart renders (`ui.rbac.userRoles`). Bound
/// cluster-wide, because the console is a fleet view.
pub const UI_USER_ROLE: &str = "kopiur-ui-user";
/// The e2e's ClusterRoleBinding of [`UI_USER_ROLE`] to the permitted subject.
pub const UI_USER_BINDING: &str = "kopiur-e2e-ui-user";
/// The in-snapshot file-browser ClusterRole (`ui.rbac.browseRole`). Deliberately
/// NOT aggregated into [`UI_USER_ROLE`], and bound only by namespaced RoleBinding:
/// granting it in a namespace grants that namespace's repository credentials.
pub const UI_BROWSE_ROLE: &str = "kopiur-ui-browse";
/// The e2e's namespaced RoleBinding of [`UI_BROWSE_ROLE`] to the permitted subject.
pub const UI_BROWSE_BINDING: &str = "kopiur-e2e-ui-browse";

/// The in-pod mount path for an isolated per-scenario repo: the PVC root is mounted
/// here and `kopia --path` points here, so the kopia repo IS this dir (one repo per
/// PVC ⇒ true isolation). A fixed path is fine because each scenario binds a
/// different PVC.
pub const ISOLATED_REPO_PATH: &str = "/repo";
/// The PV name for a scenario's isolated repo dir (`subpath`).
pub fn isolated_repo_pv(subpath: &str) -> String {
    format!("kopiur-e2e-repo-{subpath}")
}
/// The PVC name (operator namespace) for a scenario's isolated repo dir (`subpath`).
pub fn isolated_repo_pvc(subpath: &str) -> String {
    format!("kopiur-e2e-repo-{subpath}")
}
/// The node-side hostPath dir backing a scenario's isolated repo (`subpath`).
pub fn isolated_repo_hostpath(subpath: &str) -> String {
    format!("{HOSTPATH_REPOS_ROOT}/{subpath}")
}

// --- PersistentVolumeClaims ----------------------------------------------------
/// Repo PVC in the operator namespace (binds `PV_REPO`).
pub const PVC_REPO: &str = "kopiur-e2e-repo";
/// Source PVC (known data to back up); same name in both namespaces.
pub const PVC_SRC: &str = "e2e-src";
/// Restore destination PVC (dynamically provisioned; default storage class).
pub const PVC_DST: &str = "e2e-dst";

// --- node-side hostPath layout (mirrored by the mise `e2e-node-seed` task) ------
/// Writable repo dir on the node.
pub const HOSTPATH_REPO: &str = "/kopiur-e2e/repo";
/// Source data dir on the node.
pub const HOSTPATH_SRC: &str = "/kopiur-e2e/src";
/// Deliberately non-writable repo dir (root-owned 0555) for the terminal-failure
/// regression test (filesystem PermissionDenied hard-stop).
pub const HOSTPATH_RO_REPO: &str = "/kopiur-e2e/ro-repo";
/// Source dir with one UNREADABLE file (root-owned `0000` `secret.bin`, set after
/// the global 0777) for the `errorHandling.ignoreFileErrors` e2e: a default
/// backup of it fails; one with the flag succeeds. Also holds `foreign.bin`, a `0660`
/// file owned by `4242:4242`, for the #552 privileged-root-mover e2e (only a mover with
/// `DAC_OVERRIDE` reads both). Kept SEPARATE from
/// [`HOSTPATH_SRC`] so the poison file can't break every other backup test.
pub const HOSTPATH_SRC_EH: &str = "/kopiur-e2e/src-eh";
/// hostPath PV over [`HOSTPATH_SRC_EH`], operator namespace.
pub const PV_SRC_EH: &str = "kopiur-e2e-src-eh";
/// PVC (operator namespace) binding [`PV_SRC_EH`].
pub const PVC_SRC_EH: &str = "e2e-src-eh";

// --- Repository throttle (#374) ------------------------------------------------
/// The mover's log line proving `moverDefaults.throttle` reached kopia on a
/// connection (`crates/mover/src/main.rs::apply_repository_throttle`). Scenarios
/// assert on THIS, not on timing: kopia's limits only bite cold-cache backend
/// traffic, so a generous cap changes no runtime and a timing-based assertion
/// would be a silent green. Keep in lockstep with the mover's `info!` message.
pub const THROTTLE_APPLIED_LOG: &str = "applied repository throttle";

/// A deliberately NON-BINDING throttle (100 MiB/s) for the scenarios that assert
/// the throttle is applied at all. Generous on purpose: it must not move any
/// scenario's runtime, and a low byte cap is punishing out of all proportion on
/// the small-object workloads these fixtures produce.
pub const THROTTLE_BYTES_PER_SECOND: i64 = 104_857_600;

// --- Secrets -------------------------------------------------------------------
/// Filesystem-backend credentials (just `KOPIA_PASSWORD`).
pub const SECRET_FS_CREDS: &str = "kopia-creds";
/// S3-backend credentials: repo password + AWS keys in one Secret (the homelab
/// single-secret layout the mover dedupes to one `envFrom`).
pub const SECRET_S3_CREDS: &str = "kopia-s3-creds";
/// Valid S3 keys but a WRONG repo password — exercises the safe-create guard.
pub const SECRET_S3_BADPW: &str = "kopia-s3-badpw";

// --- Split-secret layout (#416) --------------------------------------------------
// The password and the backend keys live in SEPARATE Secrets, so any pod that
// env-injects only one of them fails to connect. The single-Secret fixture above
// dedupes to one `envFrom` and therefore HID the class of bug where the second
// Secret is dropped (the kopia UI server crashlooped exactly this way).
/// AWS keys ONLY (no repo password) — pair with [`SECRET_KOPIA_PW_ONLY`].
pub const SECRET_S3_KEYS_ONLY: &str = "kopia-s3-keys-only";
/// Repo password ONLY (no backend keys) — pair with [`SECRET_S3_KEYS_ONLY`].
pub const SECRET_KOPIA_PW_ONLY: &str = "kopia-password-only";

// --- S3→S3 replication isolation (crates/e2e/tests/replication.rs, #200) ---------
// Two DISJOINT, bucket-scoped MinIO users so a replication mover proves it uses the
// DESTINATION's credentials (not the source's) for `sync-to`: the source user cannot
// write the destination bucket, so if the KOPIUR_DEST_ remap were broken the sync-to
// write would be denied and the run would never succeed.
/// Repo password + the source-scoped S3 keys.
pub const SECRET_S3_REPL_SRC: &str = "kopia-s3-repl-src";
/// Repo password + the destination-scoped S3 keys.
pub const SECRET_S3_REPL_DST: &str = "kopia-s3-repl-dst";
/// Access key of the MinIO user allowed to write ONLY the source bucket.
pub const S3_REPL_SRC_KEY: &str = "replsrcuser";
/// Secret key of the source-scoped MinIO user (MinIO requires ≥8 chars).
pub const S3_REPL_SRC_SECRET: &str = "replsrcsecret123";
/// Access key of the MinIO user allowed to write ONLY the destination bucket.
pub const S3_REPL_DST_KEY: &str = "repldstuser";
/// Secret key of the destination-scoped MinIO user.
pub const S3_REPL_DST_SECRET: &str = "repldstsecret123";
/// Source bucket for the #677 apply-order scenario (a `ClusterRepository` created
/// after the `RepositoryReplication` that references it).
pub const BUCKET_REPL_APPLY_ORDER_SRC: &str = "kopiur-repl-677-src";
/// Destination bucket for the #677 apply-order scenario.
pub const BUCKET_REPL_APPLY_ORDER_DST: &str = "kopiur-repl-677-dst";
/// Source bucket for the S3→S3 isolation scenario (writable only by [`S3_REPL_SRC_KEY`]).
pub const S3_REPL_SRC_BUCKET: &str = "kopiur-repl-s2s-src";
/// Destination bucket for the S3→S3 isolation scenario (writable only by [`S3_REPL_DST_KEY`]).
pub const S3_REPL_DST_BUCKET: &str = "kopiur-repl-s2s-dst";

/// The env key kopia/the mover read the repository password from.
pub const KEY_KOPIA_PASSWORD: &str = "KOPIA_PASSWORD";
/// AWS access-key env key (kopia 0.23 reads it from the environment).
pub const KEY_AWS_ACCESS_KEY_ID: &str = "AWS_ACCESS_KEY_ID";
/// AWS secret-key env key.
pub const KEY_AWS_SECRET_ACCESS_KEY: &str = "AWS_SECRET_ACCESS_KEY";

/// The correct e2e repo password.
pub const KOPIA_PASSWORD: &str = "e2e-test-password-123";
/// A deliberately wrong password for the safe-create guard scenario.
pub const KOPIA_BADPW: &str = "this-is-the-wrong-password";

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
    // kubectl-kopiur plugin e2e (crates/e2e/tests/cli.rs).
    "kopiur-cli",
    // `migrate volsync` fork-kopia adoption: a foreign-seeded repository the
    // translated Repository adopts in place (crates/e2e/tests/cli.rs).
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
    "kopiur-proj-maint",
    "kopiur-proj-stable",
    // A browse session reads through the operator's copy, which goes with it.
    "kopiur-proj-browse",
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
    // kopia web-UI server scenario (crates/e2e/tests/lifecycle.rs): an S3-backed
    // Repository with `spec.server` whose embedded UI is GETted via the apiserver
    // Service proxy.
    "kopiur-server-ui",
    // Read-only web-UI server scenario (crates/e2e/tests/lifecycle.rs,
    // `server_read_only_ui_connects_read_only`): a distinct bucket so the
    // read-only and read-write server fixtures don't collide.
    "kopiur-server-ui-ro",
    // #416: ClusterRepository web-UI server with SPLIT password/backend Secrets
    // and `spec.server.namespace` set to a fresh namespace — proves the operator
    // mirrors EACH credential Secret next to the server and mints the mover SA
    // there (crates/e2e/tests/lifecycle.rs).
    "kopiur-crepo-server",
    // Foreign-repo import scenarios (crates/e2e/tests/import.rs): repositories +
    // snapshots created by RAW kopia (the seeder pod), then adopted by kopiur.
    "kopiur-import",
    "kopiur-import-retain",
    "kopiur-import-refresh",
    "kopiur-import-crepo",
    // TTL-rerun regression (crates/e2e/tests/ttl_rerun.rs): a foreign-owned
    // repository whose Maintenance must yield (and stay quiet after the yield
    // Job self-reaps).
    "kopiur-ttl-maint",
    // Workload identity (crates/e2e/tests/workload_identity.rs): the ONE bucket
    // with an anonymous read-write policy, so a Repository with NO static keys
    // (`auth.workloadIdentity`) round-trips through kopia's ambient credential
    // chain — the empty `--access-key=` flags resolve to anonymous in kind.
    WI_BUCKET,
    // Backend health probe (crates/e2e/tests/health_probe.rs): a dedicated bucket
    // that the test WIPES out-of-band after the Repository is Ready, to prove the
    // opt-in probe raises RepositoryVanished without recreating. Isolated so the
    // wipe can't clobber another scenario's repository.
    "kopiur-health-probe",
    // #273 bootstrap-Job churn guards (crates/e2e/tests/health_probe.rs). One bucket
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
    // RepositoryReplication to an S3 destination (crates/e2e/tests/replication.rs,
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
    // Multi-cluster shared-repository scenarios (M7a, crates/e2e/tests/multi_cluster.rs):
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
    // ClusterRepository cross-namespace adoption (M8, crates/e2e/tests/adoption.rs,
    // `cluster_repository_adoption_cross_namespace`): a foreign-seeded snapshot whose
    // identity hostname places its discovered row in the WORKLOAD namespace while the
    // adopting SnapshotPolicy lives in the OPERATOR namespace — the cluster-wide-LIST
    // adoption guard.
    "kopiur-adopt-crepo",
    // Retain-policy adoption convergence (crates/e2e/tests/adoption.rs,
    // `retain_policy_adoption_converges_without_job_churn`): a Retain +
    // keepLatest:1 policy over pre-seeded foreign history must adopt ONLY the
    // GFS-kept snapshot and then go quiet — no discovery-Job churn, no
    // discovered-row create/delete loop (the adopt/prune/rediscover livelock).
    "kopiur-adopt-retain",
    // Repository circuit breaker (#345, crates/e2e/tests/repo_breaker.rs): one
    // bucket per repository so the Degrade-mode breaker arc and the Alert-mode
    // opt-out ride the same MinIO outage (a broken Service selector) without
    // sharing a kopia repository with each other or any other scenario.
    BUCKET_BREAKER_REPO,
    BUCKET_BREAKER_ALERT,
    // Deliberate re-initialize after a wipe (#435, crates/e2e/tests/health_probe.rs,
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
/// scenario's `Repository` CR ([`OPERATOR_NS`]) — the controller resolves a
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
/// (crates/e2e/tests/repo_breaker.rs).
pub const BUCKET_BREAKER_REPO: &str = "kopiur-breaker-repo";
/// Bucket for the Alert-mode opt-out repository riding the same outage window
/// in crates/e2e/tests/repo_breaker.rs.
pub const BUCKET_BREAKER_ALERT: &str = "kopiur-breaker-alert";
/// Bucket for the #435 deliberate-re-initialize scenario: wiped mid-test, then
/// re-created by an acknowledged re-initialize.
pub const BUCKET_REINIT_ACK: &str = "kopiur-reinit-ack";

// --- SFTP backend (in-cluster atmoz/sftp server, key-based auth) ---------------
// kopia's SFTP backend has no env-var credential form, so the mover materializes
// the private key + known_hosts from the credentials Secret into files. These
// throwaway ed25519 keys exist ONLY for the ephemeral e2e cluster.
/// SFTP server image. Debian (OpenSSH 9.x), NOT `:alpine` (which now ships
/// OpenSSH 10.2p1): kopia 0.23's bundled go-ssh client hangs ~2 minutes in the
/// SFTP init handshake against OpenSSH 10.x, so the test server must run a
/// mainstream OpenSSH version (what real users run). Verified: kopia connects in
/// <100ms against 9.2 vs ~2min against 10.2.
pub const SFTP_IMAGE: &str = "atmoz/sftp:debian";
/// In-cluster SFTP host the Repository points at (must match the `known_hosts`
/// entry below — kopia matches the host key against the `--host` value).
pub const SFTP_HOST: &str = "sftp.kopiur-e2e.svc.cluster.local";
/// SFTP login user (created by the atmoz/sftp container args).
pub const SFTP_USER: &str = "kopiur";
/// SFTP login password (atmoz requires one; the mover authenticates by KEY).
pub const SFTP_PASSWORD: &str = "kopiur-sftp-pass";
/// Repository path on the server. atmoz creates `/home/<user>/kopia` owned by the
/// user; chrooted, it appears to the client as `/kopia`.
pub const SFTP_PATH: &str = "/kopia";
/// Secret holding the SFTP **client** credentials the mover reads (private key +
/// known_hosts), plus the repo password.
pub const SECRET_SFTP_CREDS: &str = "kopia-sftp-creds";
/// Secret holding the SFTP **server** material (the client's authorized public
/// key + the server's fixed host private key), mounted into the sftp Deployment.
pub const SECRET_SFTP_SERVER: &str = "sftp-server-keys";
/// Env key the mover reads the SFTP private key (PEM) from → kopia `--keyfile`.
pub const KEY_SFTP_KEY_DATA: &str = "KOPIA_SFTP_KEY_DATA";
/// Env key the mover reads the SFTP `known_hosts` entries from → `--known-hosts`.
pub const KEY_SFTP_KNOWN_HOSTS: &str = "KOPIA_SFTP_KNOWN_HOSTS";
/// Secret key (in [`SECRET_SFTP_SERVER`]) for the client's authorized public key.
pub const KEY_SFTP_AUTHORIZED: &str = "authorized_key";
/// Secret key (in [`SECRET_SFTP_SERVER`]) for the server's fixed host private key.
pub const KEY_SFTP_HOST_KEY: &str = "ssh_host_ed25519_key";
/// Secret key (in [`SECRET_SFTP_SERVER`]) for the `/etc/sftp.d` startup script.
pub const KEY_SFTP_ONLY_ED25519: &str = "only_ed25519.sh";
/// An atmoz `/etc/sftp.d` script (run before sshd starts) that restricts the
/// server to offer ONLY the pinned ed25519 host key — which is what the client's
/// `known_hosts` contains. Without this, go-ssh negotiates the server's random
/// RSA host key and fails with `knownhosts: key mismatch`.
///
/// We append `HostKeyAlgorithms` to sshd_config rather than deleting the RSA key
/// file: sshd_config still lists `HostKey …ssh_host_rsa_key`, so removing the
/// file makes sshd fail to start ("Unable to load host key"). Leaving the keys in
/// place but advertising only ed25519 keeps sshd happy and the client pinned.
pub const SFTP_ONLY_ED25519_SCRIPT: &str = "#!/bin/sh\n\
    echo 'HostKeyAlgorithms ssh-ed25519' >> /etc/ssh/sshd_config\n";

/// Client ed25519 PRIVATE key the mover authenticates with (throwaway, e2e-only).
pub const SFTP_CLIENT_PRIVATE_KEY: &str = "-----BEGIN OPENSSH PRIVATE KEY-----
b3BlbnNzaC1rZXktdjEAAAAABG5vbmUAAAAEbm9uZQAAAAAAAAABAAAAMwAAAAtzc2gtZW
QyNTUxOQAAACDDe6GHKf4Cizh0IGPh4UEzJlIOJLHbgdDTg40enJDJzQAAAJi/Bqtxvwar
cQAAAAtzc2gtZWQyNTUxOQAAACDDe6GHKf4Cizh0IGPh4UEzJlIOJLHbgdDTg40enJDJzQ
AAAEBecYsIucBEgmmLuqUgKjBzQF4RREwe1DfIgi29So4aCMN7oYcp/gKLOHQgY+HhQTMm
Ug4ksduB0NODjR6ckMnNAAAAEWtvcGl1ci1lMmUtY2xpZW50AQIDBA==
-----END OPENSSH PRIVATE KEY-----
";
/// Client ed25519 PUBLIC key, installed into the server's authorized_keys.
pub const SFTP_CLIENT_PUBLIC_KEY: &str = "ssh-ed25519 AAAAC3NzaC1lZDI1NTE5AAAAIMN7oYcp/gKLOHQgY+HhQTMmUg4ksduB0NODjR6ckMnN kopiur-e2e-client";
/// Server ed25519 host PRIVATE key (fixed, mounted into the sftp Deployment) so
/// the host key is deterministic and `known_hosts` can be pinned ahead of time.
pub const SFTP_HOST_PRIVATE_KEY: &str = "-----BEGIN OPENSSH PRIVATE KEY-----
b3BlbnNzaC1rZXktdjEAAAAABG5vbmUAAAAEbm9uZQAAAAAAAAABAAAAMwAAAAtzc2gtZW
QyNTUxOQAAACD02Wux9FAWCatn/VVx0xFZyirOKbTuylcBTH7kL+pS3AAAAJj31ogW99aI
FgAAAAtzc2gtZWQyNTUxOQAAACD02Wux9FAWCatn/VVx0xFZyirOKbTuylcBTH7kL+pS3A
AAAECe6WOgfl7XMOK04g5Pm3F6wCZu7GcOmf6Kd3hiOtr9VfTZa7H0UBYJq2f9VXHTEVnK
Ks4ptO7KVwFMfuQv6lLcAAAAD2tvcGl1ci1lMmUtaG9zdAECAwQFBg==
-----END OPENSSH PRIVATE KEY-----
";
/// The matching `known_hosts` line (host + server host public key, no comment).
/// kopia verifies the server's ed25519 host key against this.
pub const SFTP_KNOWN_HOSTS: &str = "sftp.kopiur-e2e.svc.cluster.local ssh-ed25519 AAAAC3NzaC1lZDI1NTE5AAAAIPTZa7H0UBYJq2f9VXHTEVnKKs4ptO7KVwFMfuQv6lLc";

// --- WebDAV backend (in-cluster bytemark/webdav server, HTTP basic auth) -------
/// WebDAV server image (Apache + mod_dav, basic auth via env).
pub const WEBDAV_IMAGE: &str = "bytemark/webdav:2.4";
/// In-cluster WebDAV collection URL the Repository points at.
pub const WEBDAV_URL: &str = "http://webdav.kopiur-e2e.svc.cluster.local/";
/// WebDAV basic-auth username / password (shared by the server env and the
/// credentials Secret the mover reads).
pub const WEBDAV_USER: &str = "kopiur";
/// WebDAV basic-auth password.
pub const WEBDAV_PASSWORD: &str = "kopiur-webdav-pass";
/// Secret holding the WebDAV credentials the mover reads (+ repo password).
pub const SECRET_WEBDAV_CREDS: &str = "kopia-webdav-creds";
/// Env key the mover/kopia read the WebDAV username from.
pub const KEY_WEBDAV_USERNAME: &str = "KOPIA_WEBDAV_USERNAME";
/// Env key the mover/kopia read the WebDAV password from.
pub const KEY_WEBDAV_PASSWORD: &str = "KOPIA_WEBDAV_PASSWORD";

// --- HTTP header-echo receiver (hooks e2e, #290) -------------------------------
/// Echo server that logs every request (method, path, headers) as one JSON
/// object on stdout — the only way to PROVE a hook header arrived. The WebDAV
/// fixture's Apache mod_dav cannot: the filesystem DAV provider does not persist
/// a PUT's `Content-Type` (GET re-derives it from the extension), and its access
/// log omits arbitrary request headers. Pinned tag verified present on the
/// registry (`docker manifest inspect mendhak/http-https-echo:37`); the echo
/// answers 200 on every path, so a mover/controller POST to any path is logged.
pub const HTTP_ECHO_IMAGE: &str = "mendhak/http-https-echo:37";
/// In-cluster URL the `httpRequest` hook posts to (Service `http-echo`, HTTP
/// port 8080). Host is composed the same way as [`WEBDAV_URL`] etc. —
/// `<svc>.kopiur-e2e.svc.cluster.local`.
pub const HTTP_ECHO_URL: &str = "http://http-echo.kopiur-e2e.svc.cluster.local:8080/kopiur-hook";

// --- rclone backend (rclone `s3` remote → the same in-cluster MinIO) -----------
/// Secret holding the rclone config the mover materializes (+ repo password).
pub const SECRET_RCLONE_CREDS: &str = "kopia-rclone-creds";
/// Env key the mover reads the `rclone.conf` contents from → rclone `--config`.
pub const KEY_RCLONE_CONFIG: &str = "KOPIA_RCLONE_CONFIG";
/// rclone `remote:path` the Repository points at (remote defined in the config
/// below; targets the `kopiur-rclone` MinIO bucket).
pub const RCLONE_REMOTE_PATH: &str = "miniors3:kopiur-rclone/repo";

// --- NFS backend (in-cluster NFS server; inline-NFS filesystem repo + source) --
/// In-cluster NFS server image — `janeczku/nfs-ganesha`, a **userspace**
/// NFS-Ganesha server. Configured via `EXPORT_PATH`/`PSEUDO_PATH`/`PROTOCOLS`
/// env (see [`crate::builders::nfs_deployment`]). Serves NFSv4 on port 2049.
///
/// Crucially userspace: unlike a kernel-`nfsd` image (the old
/// `obeone/nfs-server`, which loaded the host `nfsd` module and needed
/// `privileged` + a runner kernel that actually provides `nfsd` — flaky on
/// GitHub hosted runners, where the deployment never became ready in 180s), this
/// implements NFS entirely in user space, so it starts anywhere with just the
/// `SYS_ADMIN` + `DAC_READ_SEARCH` capabilities — no kernel module, no
/// `privileged`.
///
/// Pinned by **digest** (never `:latest`): a community image can't change under
/// us once pinned. Must still be verified on a real kind cluster before trusting
/// a green run — same hard-won lesson as the SFTP image (see [`SFTP_IMAGE`]): a
/// server the client can't actually talk to fails slowly and confusingly. Also
/// preloaded by the `minio-preload` mise task so CI doesn't pull it in-cluster.
///
/// This image is Ganesha 2.3.2, which breaks newer kernel NFS clients on v4.1+
/// ("Remote I/O error" on the export root). The `node-seed` mise task pins the
/// node's NFS mounts to v4.0 to compensate. Revisit that pin if you replace
/// this image.
pub const NFS_IMAGE: &str =
    "janeczku/nfs-ganesha@sha256:17fe1813fd20d9fdfa497a26c8a2e39dd49748cd39dbb0559df7627d9bcf4c53";
/// Tiny shell image for hook workloads / one-shot helper pods (sentinel writers,
/// readers). Digest-pinned (`busybox:1.37.0`); preloaded by `node-seed` so the
/// Filesystem-only shards never pull in-cluster.
pub const BUSYBOX_IMAGE: &str =
    "busybox@sha256:9532d8c39891ca2ecde4d30d7710e01fb739c87a8b9299685c63704296b16028";
/// The nfs `Service` FQDN, kept for documentation/reference only. Scenarios do
/// **not** mount by this name: the in-tree NFS volume is mounted by the kubelet
/// in the node's host network namespace, which has no cluster DNS, so a mount by
/// FQDN fails with `mount.nfs: Failed to resolve server`. Use
/// [`crate::world::World::nfs_host`] (the Service ClusterIP, routable from the
/// node via kube-proxy) for `volume.nfs.server` / `source.nfs.server` instead.
pub const NFS_HOST: &str = "nfs.kopiur-e2e.svc.cluster.local";
/// Directory the server exports (backed by an `emptyDir` mounted here in the NFS
/// pod, passed to Ganesha as `EXPORT_PATH`). This is the **server-side** path;
/// clients mount [`NFS_MOUNT_PATH`], not this — see that const for why they differ.
pub const NFS_EXPORT_PATH: &str = "/exports";
/// Path a **client** (the Repository's `volume.nfs.path` / a `source.nfs.path`)
/// mounts. Ganesha is configured with `PSEUDO_PATH=/`, so over NFSv4 the export
/// ([`NFS_EXPORT_PATH`]) is reached at the pseudo-root `/`, not `/exports`.
pub const NFS_MOUNT_PATH: &str = "/";
/// Secret holding just the repo password for the NFS/filesystem repo.
pub const SECRET_NFS_CREDS: &str = "kopia-nfs-creds";
/// GID that owns the **group-restricted** subdirectory of the NFS export, exercising
/// the real-world "export owned by a dedicated GID, apps run as other UIDs" case.
/// The init container creates it `root:NFS_REPO_GID` mode `2770` — writable only via
/// the group, NOT by the default mover uid ([`MOVER_UID`]) alone. A mover/server
/// reaches it only when it carries this GID as a `supplementalGroups` entry
/// (`fsGroup` being a no-op on NFS). Distinct from any real cluster GID.
pub const NFS_REPO_GID: i64 = 3001;
/// Client mount path for the group-restricted subdir (under the `PSEUDO_PATH=/`
/// root). The Repository sets `volume.nfs.path` to this; the export dir on the
/// server is `NFS_EXPORT_PATH` + this.
pub const NFS_GROUP_REPO_PATH: &str = "/grouprepo";
/// Client mount path for the **plain** (world-writable) repo subdir. NFS consumers
/// mount their own subtree, never the bare pseudo-root: a foreign sibling like
/// [`NFS_GROUP_REPO_PATH`] (mode `2770`, unreadable by the mover uid) lives at the
/// export root, and kopia's `repository create` / `snapshot create` recurse into
/// every child of the path they're given — so pointing a repo or source at `/`
/// would trip on `grouprepo` with `permission denied`. The init container creates
/// this `0777`; the export dir on the server is `NFS_EXPORT_PATH` + this.
pub const NFS_REPO_PATH: &str = "/repo";
/// Client mount path for the NFS **source** subtree (the `source.nfs.path` a
/// `SnapshotPolicy` snapshots). Its own `0777` subdir for the same reason as
/// [`NFS_REPO_PATH`]: a snapshot of the bare pseudo-root would recurse into the
/// group-restricted [`NFS_GROUP_REPO_PATH`] sibling and fail `permission denied`.
pub const NFS_SOURCE_PATH: &str = "/source";

// --- foreign-repo seeder (tests/import.rs) --------------------------------------
/// The locally-built mover image (loaded into kind by `images-load`). The import
/// e2e re-uses it to run RAW `kopia` against MinIO — creating a repository and
/// snapshots OUTSIDE kopiur, under foreign identities — because it ships the
/// exact kopia binary the operator runs (and the image is already in the node,
/// so no extra pull). Distroless: every kopia invocation is one exec-style
/// (init)container, no shell.
pub const MOVER_IMAGE: &str = "kopiur/mover:e2e";
/// Path of the kopia binary inside [`MOVER_IMAGE`] (see docker/Dockerfile.mover).
pub const KOPIA_BIN: &str = "/usr/local/bin/kopia";

// --- slow-mover fixture (crates/e2e/src/slow_mover.rs) --------------------------
/// The e2e-only SLOW mover image: [`MOVER_IMAGE`] with a busybox entrypoint that
/// sleeps before exec'ing the real mover, so a mover Job holds its concurrency
/// slot for a deterministic window (docker/Dockerfile.mover-slow). Built and
/// kind-loaded by the `image-mover-slow`/`images-load` tasks in
/// `crates/e2e/mise.toml`; a hermetic test in this module asserts that lockstep.
///
/// Swapped in at runtime by [`crate::slow_mover`], never by the chart.
pub const SLOW_MOVER_IMAGE: &str = "kopiur/mover-slow:e2e";

/// The mover image reference EXACTLY as the chart renders it into
/// `KOPIUR_MOVER_IMAGE` (`deploy/e2e/values.yaml`, `mover.image`).
///
/// Same image as [`MOVER_IMAGE`] — containerd normalizes `kopiur/mover:e2e` to
/// `docker.io/kopiur/mover:e2e` — but restoring the fixture writes THIS spelling
/// so the Deployment goes back byte-identical to its installed state, leaving no
/// phantom drift for a `helm diff`, a re-`helm upgrade`, or an assertion that
/// reads the env value. A hermetic test keeps it in lockstep with the values file.
pub const CHART_MOVER_IMAGE: &str = "docker.io/kopiur/mover:e2e";

// --- operator Deployment (the chart's controller workload) ----------------------
/// The operator controller `Deployment` the chart installs (`<release>-controller`,
/// release `kopiur`) in [`OPERATOR_NS`]. Patch target for the scenarios that
/// reshape the running operator (mover image, env knobs); always restore it.
pub const CONTROLLER_DEPLOYMENT: &str = "kopiur-controller";
/// The controller container's name inside [`CONTROLLER_DEPLOYMENT`]
/// (`deploy/helm/kopiur/templates/deployment.tpl`) — the strategic-merge key for
/// container-scoped patches.
pub const CONTROLLER_CONTAINER: &str = "controller";
/// Controller env naming the image used for mover Jobs
/// (`crates::controller::config::MOVER_IMAGE_ENV`). Mirrored here as a DELIBERATE
/// literal: the e2e crate does not depend on the controller crate, and this is a
/// wire contract the harness writes — a rename must fail the e2e run loudly.
pub const MOVER_IMAGE_ENV: &str = "KOPIUR_MOVER_IMAGE";

// --- identity / apply ----------------------------------------------------------
/// Distroless-nonroot uid the controller AND mover Jobs share so a hostPath repo
/// (written 0700 by kopia) is accessible to both.
pub const MOVER_UID: i64 = 65532;
/// Server-side-apply field manager for objects the e2e harness owns.
pub const FIELD_MANAGER: &str = "kopiur-e2e";

#[cfg(test)]
mod tests {
    use super::*;

    /// [`REPO_SUBPATHS`] and the `node-seed` mise task must list exactly the
    /// same directories.
    ///
    /// This pairing has bitten this repo repeatedly, and it fails in the worst
    /// possible way: a scenario adds a subpath to the Rust list only, the PVC
    /// binds to a hostPath directory that was never created, and the mover's
    /// failure looks like a kopia/permissions problem several minutes into a
    /// CI-only run. The reverse (a stale entry in the shell loop) is harmless
    /// but rots. Neither is caught by anything else, so it is caught here — in
    /// the hermetic suite, seconds after the edit.
    #[test]
    fn every_repo_subpath_is_seeded_by_the_node_seed_task() {
        // CARGO_MANIFEST_DIR = crates/e2e; mise.toml is the crate's own.
        let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("mise.toml");
        let toml = std::fs::read_to_string(&path)
            .unwrap_or_else(|e| panic!("crates/e2e/mise.toml must be readable: {e}"));
        // The one `for s in <subpaths>; do` loop in the node-seed task. Matched
        // on the loop variable rather than the task name so a reformat of the
        // surrounding script cannot make this test silently vacuous.
        let seeded: Vec<&str> = toml
            .lines()
            .find_map(|l| {
                let rest = l.trim().strip_prefix("for s in ")?;
                rest.split_once("; do").map(|(list, _)| list)
            })
            .unwrap_or_else(|| {
                panic!("crates/e2e/mise.toml no longer has a `for s in ...; do` node-seed loop")
            })
            .split_whitespace()
            .collect();

        let in_rust: std::collections::BTreeSet<&str> = REPO_SUBPATHS.iter().copied().collect();
        let in_mise: std::collections::BTreeSet<&str> = seeded.iter().copied().collect();
        let missing: Vec<&&str> = in_rust.difference(&in_mise).collect();
        let extra: Vec<&&str> = in_mise.difference(&in_rust).collect();
        assert!(
            missing.is_empty(),
            "REPO_SUBPATHS lists {missing:?}, which the node-seed task never creates — the PVC \
             would bind to a hostPath directory that does not exist. Add them to the `for s in \
             ...` loop in crates/e2e/mise.toml"
        );
        assert!(
            extra.is_empty(),
            "the node-seed task creates {extra:?}, which no scenario claims — drop them from \
             crates/e2e/mise.toml or add them to REPO_SUBPATHS"
        );
        // Duplicates in either list are a copy/paste slip, not a lockstep
        // failure, and would make the set comparison above pass regardless.
        assert_eq!(
            in_rust.len(),
            REPO_SUBPATHS.len(),
            "duplicate in REPO_SUBPATHS"
        );
        assert_eq!(
            in_mise.len(),
            seeded.len(),
            "duplicate in the node-seed loop"
        );
    }

    fn e2e_dir() -> std::path::PathBuf {
        std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR"))
    }

    fn read(rel: &str) -> String {
        let path = e2e_dir().join(rel);
        std::fs::read_to_string(&path)
            .unwrap_or_else(|e| panic!("{} must be readable: {e}", path.display()))
    }

    /// The slow-mover fixture image must actually be BUILT and LOADED into kind
    /// under exactly [`SLOW_MOVER_IMAGE`].
    ///
    /// Same failure mode as the subpath lockstep above, one layer up: a scenario
    /// points `KOPIUR_MOVER_IMAGE` at a tag the harness never built, every mover
    /// Job wedges in `ErrImageNeverPull`, and the only symptom is a timeout
    /// minutes into a CI-only run. Caught here in the hermetic suite instead.
    #[test]
    fn slow_mover_image_is_built_and_loaded_by_the_mise_tasks() {
        let toml = read("mise.toml");
        assert!(
            toml.contains(&format!("-t {SLOW_MOVER_IMAGE}")),
            "crates/e2e/mise.toml no longer tags the slow-mover fixture `{SLOW_MOVER_IMAGE}` \
             (expected a `docker build ... -t {SLOW_MOVER_IMAGE}` in the `image-mover-slow` task)"
        );
        let load = toml
            .lines()
            .find(|l| l.trim_start().starts_with("kind load docker-image"))
            .unwrap_or_else(|| {
                panic!("crates/e2e/mise.toml no longer has a `kind load docker-image` line")
            });
        for image in [MOVER_IMAGE, SLOW_MOVER_IMAGE] {
            assert!(
                load.split_whitespace().any(|w| w == image),
                "`{image}` is not in the `kind load docker-image` line of crates/e2e/mise.toml, \
                 so a pod referencing it can never start (pullPolicy is Never): {load}"
            );
        }
        // The build step is only reachable once the real mover image exists, and
        // `images-load` is the single step both the local and CI paths run.
        assert!(
            toml.contains("mise run //crates/e2e:image-mover-slow"),
            "nothing invokes the `image-mover-slow` task — CI shards skip `images` \
             (KOPIUR_E2E_SKIP_BUILD=1), so the build must hang off `images-load`"
        );
    }

    /// [`CHART_MOVER_IMAGE`] must be exactly what `deploy/e2e/values.yaml`
    /// renders, or restoring the fixture leaves the controller Deployment
    /// subtly different from its helm-installed state.
    #[test]
    fn chart_mover_image_matches_the_e2e_values_file() {
        let values = read("../../deploy/e2e/values.yaml");
        // The `mover:` block's image repository + tag (the only
        // `repository: docker.io/kopiur/mover` line in the file). The TAG is read
        // from the file too rather than hardcoded: a values-file retag would
        // otherwise leave this assertion passing against a tag the chart no longer
        // renders, which is the exact drift it exists to catch.
        let mut lines = values.lines().map(str::trim);
        let repo = lines
            .by_ref()
            .filter_map(|l| l.strip_prefix("repository: "))
            .find(|r| r.ends_with("/mover"))
            .unwrap_or_else(|| {
                panic!("deploy/e2e/values.yaml has no mover image `repository:` line")
            });
        // The `tag:` immediately following that repository line, inside the same
        // `mover.image` block.
        let tag = lines
            .find_map(|l| l.strip_prefix("tag: "))
            .unwrap_or_else(|| {
                panic!("deploy/e2e/values.yaml's mover image block has no `tag:` line")
            });
        assert_eq!(
            CHART_MOVER_IMAGE,
            format!("{repo}:{tag}"),
            "CHART_MOVER_IMAGE drifted from deploy/e2e/values.yaml's mover.image — restoring the \
             slow-mover fixture would write an env value the chart never rendered"
        );
        // Same image, two spellings: keep the tag identical so they cannot
        // silently diverge to different builds.
        assert!(
            CHART_MOVER_IMAGE.ends_with(MOVER_IMAGE),
            "CHART_MOVER_IMAGE ({CHART_MOVER_IMAGE}) must be the registry-qualified form of \
             MOVER_IMAGE ({MOVER_IMAGE})"
        );
    }

    /// The fixture image's build inputs must exist and stay wired to each other.
    #[test]
    fn slow_mover_dockerfile_wires_the_entrypoint_script() {
        let dockerfile = read("../../docker/Dockerfile.mover-slow");
        let script_path = "docker/slow-mover-entrypoint.sh";
        assert!(
            dockerfile.contains(script_path),
            "docker/Dockerfile.mover-slow no longer COPYs {script_path}"
        );
        assert!(
            dockerfile.contains(crate::slow_mover::DELAY_ENV),
            "docker/Dockerfile.mover-slow no longer bakes a default \
             {} — the fixture would fall back to the script's own default only",
            crate::slow_mover::DELAY_ENV
        );

        let script = read("../../docker/slow-mover-entrypoint.sh");
        for env in [
            crate::slow_mover::DELAY_ENV,
            crate::slow_mover::DELAY_OPS_ENV,
        ] {
            assert!(
                script.contains(env),
                "{script_path} never reads {env}, so the harness helper's knob is inert"
            );
        }
        // The script must exec the real mover, not re-run itself.
        assert!(
            script.contains("exec \"$MOVER\" \"$@\"")
                && script.contains("MOVER=/usr/local/bin/kopiur-mover"),
            "{script_path} must end by exec'ing /usr/local/bin/kopiur-mover with the original argv"
        );
    }
}
