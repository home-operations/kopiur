//! PersistentVolumes, PersistentVolumeClaims, the per-scenario isolated repo
//! directories, and the node-side hostPath layout they bind to.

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
/// it needs its own PV over the same source dir). See [`PROJECTION_NS`](super::PROJECTION_NS).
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
    // Mass-deletion protection scenarios (crates/e2e/tests/mass_deletion/). Each
    // needs its OWN kopia repository so snapshot counts (schedule-cascade retain,
    // breaker hold/drain, retention-prune) never leak between scenarios.
    "massdel-cascade",
    "massdel-breaker",
    "massdel-prune",
    // M5b batch-dispatcher scenarios (mass_deletion/ scenarios 5-8): batch-of-1
    // unification, no-overlap concurrency, throttle cap, and outage retry (the
    // outage one flips its repo dir read-only at runtime, so it MUST be isolated).
    "massdel-single",
    "massdel-nooverlap",
    "massdel-throttle",
    "massdel-outage",
    // #477: a raised spec.concurrency.maxConcurrentDeleteJobs lets batches overlap.
    "massdel-cap2",
    // Final-review flagship counterexample (mass_deletion/ scenario 9): a held
    // external wave must not be swept into a concurrent breaker-exempt prune's batch.
    "massdel-heldprune",
    // #582: a Persistent moverDefaults.cache gives snapdel Jobs a warm cache PVC.
    "massdel-cache",
    // Policy-cascade + adoption scenarios (feat/policy-cascade-adoption, M8). Each
    // needs its OWN kopia repository so adoption/retention/cascade counts never leak
    // between scenarios. adoption.rs: the #210 adopt-then-prune acceptance test
    // (`adopt-prune`) and the adoption opt-out (`adopt-ignore`); mass_deletion/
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
    // Phase-3 recorded-identity restore (restore/recorded_identity.rs::restore_inherits_recorded_identity_and_holds_without_it):
    // the whole repo runs at uid/gid 3001 (bootstrap AND backup — kopia's 0600 control
    // files must share one owner), so it cannot share the restore shard's 65532 seed repo.
    "recrestore",
    // #689 partial in-place restore (restore.rs::
    // partial_in_place_restore_brings_back_only_the_selected_paths): backs up its
    // OWN mutable live PVC, so its kopia repo must not mix with the shared seed's.
    "partial",
    // #832 per-recipe placement (restore/unbound_placement.rs): flips its OWN
    // repository to `sourceColocation.mode: Required` mid-scenario, which no
    // shared repository can tolerate.
    "unboundplace",
    // #380: the waitTimeout window must open when the restore can first PROCEED
    // (repository Ready), not at the Restore's creation — needs its own repo, created
    // SUSPENDED so it is cold until the scenario releases it.
    "waitanchor",
    // #393: the readiness gate must PARK (no `waitStartedAt`) while the repository
    // referent does not exist. Distinct from `waitanchor`, whose repository
    // pre-exists (suspended): here the `Repository` and the `SnapshotPolicy` are
    // created MID-TEST, so the shard must start with no repository at all.
    "waitref",
    // SnapshotReplication (issue #368, crates/e2e/tests/snapshot_replication/):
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
    // #935 lost copies (snapshot_replication/stale_copies.rs): the scenario
    // deletes a manifest from the destination with raw kopia and asserts the
    // exact manifest set afterwards.
    "srepl-stale-src",
    "srepl-stale-dst",
    // SnapshotPolicy multi-repository fan-out (issue #368 Feature B,
    // crates/e2e/tests/multi_repository/): every scenario needs TWO isolated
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
    // #380 `spec.seed` DR drill (crates/e2e/tests/seed/). Every one of these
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
    // Per-repository mover-Job concurrency (crates/e2e/tests/concurrency/).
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
    // The verify cap (`maxConcurrentVerifyJobs`, #892, verify_cap.rs). Its own
    // repo for the same reason: the scenario counts the verify Jobs live
    // against ONE repository, and a neighbour's verify would occupy the slot.
    "conc-verify-cap",
    // `concurrencyPolicy: Replace` (concurrency.rs scenario 5). Its own repo
    // because it arms the mass-deletion breaker at `threshold: 1` — the most
    // sensitive setting there is — and any other scenario's external Snapshot
    // delete against a shared repository would trip it.
    "conc-replace",
    // The web console e2e (tests/ui/). Its own repo: the browse scenarios hold a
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
    // (repository_lifecycle/).
    "pwkey",
    // `execution.mode: Central` (central_execution/): the central backup, the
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
    // #933 partial snapshots of a failed backup (terminal_failure.rs): the
    // assertion is the exact set of manifests in the repository.
    "failpartial",
    // The directly connected half of the fan-out policies (kopia_server/).
    "kserver",
];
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
/// Refuse a scenario repo `subpath` that is not in [`REPO_SUBPATHS`].
///
/// The isolated repo PV is `hostPath.type: Directory`, and only the
/// directories of [`REPO_SUBPATHS`] are created on the node (the `node-seed`
/// mise task; a hermetic test keeps the two lists equal). A PV over any other
/// subpath still binds, so nothing fails until the repository's first mover
/// pod sits in `ContainerCreating` on `FailedMount` and the bootstrap Job runs
/// out its deadline minutes later — a failure that reads like a kopia or
/// permissions problem. Panicking here turns that into an immediate one that
/// names the fix.
///
/// # Panics
///
/// When `subpath` is not in [`REPO_SUBPATHS`].
pub fn assert_repo_subpath_is_seeded(subpath: &str) {
    assert!(
        REPO_SUBPATHS.contains(&subpath),
        "repo subpath {subpath:?} is not in REPO_SUBPATHS, so the node-seed task never creates \
         {HOSTPATH_REPOS_ROOT}/{subpath} and every mover pod of a repository over it would hang \
         in ContainerCreating (hostPath type Directory). Add {subpath:?} to REPO_SUBPATHS in \
         crates/e2e/src/consts/volumes.rs AND to the `for s in ...` loop of the node-seed task \
         in crates/e2e/mise.toml, then re-run `mise run //crates/e2e:node-seed`"
    );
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
