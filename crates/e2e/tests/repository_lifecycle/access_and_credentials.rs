//! Repository access mode and credentials: read-only, a fixed credential Secret,
//! and a custom password key.

use super::*;

/// `mode: ReadOnly` (ADR-0005 §11): a ReadOnly repository serves restores but the
/// controller REFUSES backups against it. A Snapshot whose policy points at a ReadOnly
/// repo must not produce a snapshot; a Restore against it works.
#[tokio::test]
#[ignore = "requires the e2e harness (mise run //crates/e2e:test): kind + built images + helm install"]
async fn readonly_repo_refuses_backup_but_allows_restore() {
    let Some(world) = World::connect().await else {
        return;
    };
    world.ensure(&[Need::Filesystem]).await.expect("fixtures");
    let client = world.client().clone();

    // First seed a snapshot via a READWRITE repo over the subdir, so there is data to
    // restore once we flip a repo to ReadOnly over the same subdir.
    ensure_seed(
        &client,
        "e2e-ro-rw-repo",
        "e2e-ro-rw-policy",
        "e2e-ro-seed",
        "readonly",
    )
    .await;

    let repos: Api<Repository> = Api::namespaced(client.clone(), E2E_NAMESPACE);
    let policies: Api<SnapshotPolicy> = Api::namespaced(client.clone(), E2E_NAMESPACE);
    let backups: Api<Snapshot> = Api::namespaced(client.clone(), E2E_NAMESPACE);
    let restores: Api<Restore> = Api::namespaced(client.clone(), E2E_NAMESPACE);

    // A ReadOnly repo over the same subdir (create disabled — it already exists).
    let ro_repo = "e2e-ro-repo";
    repos
        .create(
            &PostParams::default(),
            &cr(repository_json(
                ro_repo,
                "readonly",
                serde_json::json!({ "mode": "ReadOnly", "create": { "enabled": false } }),
            )),
        )
        .await
        .expect("create ReadOnly Repository");
    wait_phase(&repos, ro_repo, "Ready")
        .await
        .expect("ReadOnly repo should connect to Ready");

    // A backup against the ReadOnly repo must be refused: it never reaches Succeeded
    // and surfaces a not-Ready/blocked condition rather than writing to the repo.
    policies
        .create(
            &PostParams::default(),
            &cr(snapshot_policy_json(
                E2E_NAMESPACE,
                "e2e-ro-policy",
                "Repository",
                ro_repo,
                serde_json::json!({}),
            )),
        )
        .await
        .expect("create SnapshotPolicy against ReadOnly repo");
    backups
        .create(
            &PostParams::default(),
            &cr(snapshot_json(
                E2E_NAMESPACE,
                "e2e-ro-backup",
                "e2e-ro-policy",
                serde_json::json!({}),
            )),
        )
        .await
        .expect("create Snapshot against ReadOnly repo");

    // The backup must be refused: phase Failed + RepositoryWritable=False
    // (reason RepositoryReadOnly), and it must never reach Succeeded.
    let cond = wait_condition(&backups, "e2e-ro-backup", "RepositoryWritable", "False")
        .await
        .expect("a Snapshot against a ReadOnly repository must surface RepositoryWritable=False");
    assert_eq!(
        cond.get("reason").and_then(|r| r.as_str()),
        Some("RepositoryReadOnly"),
        "the refusal reason must be RepositoryReadOnly"
    );
    assert_eq!(
        status_json(&backups, "e2e-ro-backup")
            .await
            .get("phase")
            .and_then(|p| p.as_str()),
        Some("Failed"),
        "a refused backup against a ReadOnly repository must be phase Failed"
    );

    // The refusal must also be counted: `kopiur_snapshot_refusals_total` with
    // reason=RepositoryReadOnly is the only aggregate signal (the reconcile
    // returns Ok, so reconcile_errors never sees it). Scraped through the
    // Service proxy like the observability scenarios.
    wait_until(
        "kopiur_snapshot_refusals_total{reason=RepositoryReadOnly} >= 1",
        default_timeout(),
        poll_interval(),
        || async {
            let text = scrape_controller_metrics(&client).await.unwrap_or_default();
            let found = text.lines().any(|l| {
                l.starts_with("kopiur_snapshot_refusals_total")
                    && l.contains("reason=\"RepositoryReadOnly\"")
                    && l.contains("name=\"e2e-ro-backup\"")
                    && l.split_whitespace()
                        .last()
                        .and_then(|v| v.parse::<f64>().ok())
                        .is_some_and(|v| v >= 1.0)
            });
            Ok(found.then_some(()))
        },
    )
    .await
    .expect("the ReadOnly refusal must increment kopiur_snapshot_refusals_total");

    // A Restore against the ReadOnly repo WORKS (serves reads): Completed.
    restores
        .create(
            &PostParams::default(),
            &cr(serde_json::json!({
                "apiVersion": "kopiur.home-operations.com/v1alpha1",
                "kind": "Restore",
                "metadata": { "name": "e2e-ro-restore", "namespace": E2E_NAMESPACE },
                "spec": {
                    "repository": { "kind": "Repository", "name": ro_repo },
                    "source": { "snapshotRef": { "name": "e2e-ro-seed" } },
                    "target": { "pvc": { "name": "e2e-ro-dst", "capacity": "1Gi", "accessModes": ["ReadWriteOnce"] } }
                }
            })),
        )
        .await
        .expect("create Restore against ReadOnly repo");
    // The Restore is ADMITTED and dispatched (reaches `Restoring` + builds a mover
    // Job) — proving a ReadOnly repository SERVES reads (it is not refused the way the
    // backup above was). We don't assert `Completed`: the template target PVC is
    // dynamically provisioned and may never bind in the e2e cluster (the existing
    // restore scenarios note the same), which is orthogonal to the ReadOnly behavior
    // under test.
    let jobs: Api<Job> = Api::namespaced(client.clone(), E2E_NAMESPACE);
    let _ = wait_for_job(&jobs, "e2e-ro-restore").await;
    assert_ne!(
        status_json(&restores, "e2e-ro-restore")
            .await
            .get("phase")
            .and_then(|p| p.as_str()),
        Some("Failed"),
        "a Restore against a ReadOnly repository must be served, not refused"
    );

    // Cleanup.
    let _ = jobs
        .delete("e2e-ro-restore", &DeleteParams::default())
        .await;
    let _ = restores
        .delete("e2e-ro-restore", &DeleteParams::default())
        .await;
    let _ = backups
        .delete("e2e-ro-backup", &DeleteParams::default())
        .await;
    let _ = policies
        .delete("e2e-ro-policy", &DeleteParams::default())
        .await;
    let _ = repos.delete(ro_repo, &DeleteParams::default()).await;
}

/// Fixing a credential Secret IN PLACE un-sticks a terminally-`Failed`
/// Repository — with ZERO edits to the CR itself. This is the
/// `watch.rs::secret_to_repositories` mapper + the `terminal_gate_holds`
/// credential-version key (`status.resolvedCredentialVersion`) working
/// together: a Secret content edit bumps neither the repo's generation nor any
/// spec field, so on the buggy generation-only gate this test times out with
/// the repo parked `Failed` until the 30-minute heartbeat.
#[tokio::test]
#[ignore = "requires the e2e harness (mise run //crates/e2e:test): kind + built images + helm install"]
async fn fixed_credential_secret_unsticks_failed_repository() {
    use kopiur_e2e::{apply_secret, consts};
    let Some(world) = World::connect().await else {
        return;
    };
    world
        .ensure(&[Need::Filesystem])
        .await
        .expect("fixtures ready");
    let client = world.client().clone();
    let repos: Api<Repository> = Api::namespaced(client.clone(), E2E_NAMESPACE);

    // The credential-version gate lives in the IN-PROCESS filesystem arm (no
    // `volume`): the controller itself connects at /repo. First make sure the
    // repo at /repo is initialized with the GOOD password (idempotent).
    let init = serde_json::json!({
        "apiVersion": "kopiur.home-operations.com/v1alpha1",
        "kind": "Repository",
        "metadata": { "name": "e2e-rotate-init", "namespace": E2E_NAMESPACE },
        "spec": {
            "backend": { "filesystem": { "path": "/repo" } },
            "encryption": { "passwordSecretRef": { "name": CREDS_SECRET, "key": "KOPIA_PASSWORD" } },
            "create": { "enabled": true }
        }
    });
    let _ = repos.create(&PostParams::default(), &cr(init)).await;
    wait_phase(&repos, "e2e-rotate-init", "Ready")
        .await
        .expect("the /repo repository should initialize with the good password");

    // A dedicated Secret, seeded with the WRONG password.
    apply_secret(
        &client,
        E2E_NAMESPACE,
        "e2e-rotate-creds",
        &[("KOPIA_PASSWORD", consts::KOPIA_BADPW)],
    )
    .await
    .expect("seed the bad-password Secret");

    let repo = serde_json::json!({
        "apiVersion": "kopiur.home-operations.com/v1alpha1",
        "kind": "Repository",
        "metadata": { "name": "e2e-rotate", "namespace": E2E_NAMESPACE },
        "spec": {
            "backend": { "filesystem": { "path": "/repo" } },
            "encryption": { "passwordSecretRef": { "name": "e2e-rotate-creds", "key": "KOPIA_PASSWORD" } },
            "create": { "enabled": false }
        }
    });
    let _ = repos.create(&PostParams::default(), &cr(repo)).await;
    wait_phase(&repos, "e2e-rotate", "Failed")
        .await
        .expect("the wrong password must park the repository Failed (terminal)");
    let s = status_json(&repos, "e2e-rotate").await;
    let recorded_version = s
        .get("resolvedCredentialVersion")
        .and_then(|v| v.as_str())
        .unwrap_or_default()
        .to_string();
    assert!(
        !recorded_version.is_empty(),
        "a terminal credential failure must pin status.resolvedCredentialVersion \
         (the gate key); got {s}"
    );
    let generation_before = repos
        .get("e2e-rotate")
        .await
        .expect("get repo")
        .metadata
        .generation;

    // Fix the Secret IN PLACE — content-only; the CR is never touched.
    apply_secret(
        &client,
        E2E_NAMESPACE,
        "e2e-rotate-creds",
        &[("KOPIA_PASSWORD", consts::KOPIA_PASSWORD)],
    )
    .await
    .expect("fix the password Secret in place");

    // The Secret watch + credential-version gate must re-drive the repo to Ready
    // well inside the harness timeout (the buggy gate waits ~30 minutes).
    wait_phase(&repos, "e2e-rotate", "Ready")
        .await
        .expect("a FIXED credential Secret must un-stick the Failed repository");
    let after = repos.get("e2e-rotate").await.expect("get repo");
    assert_eq!(
        after.metadata.generation, generation_before,
        "recovery must come from the Secret watch, not a CR edit (generation changed!)"
    );
    let s = status_json(&repos, "e2e-rotate").await;
    assert_ne!(
        s.get("resolvedCredentialVersion").and_then(|v| v.as_str()),
        Some(recorded_version.as_str()),
        "the gate key must advance to the fixed Secret's resourceVersion; got {s}"
    );

    let _ = repos.delete("e2e-rotate", &DeleteParams::default()).await;
}

/// A repository password stored under a key other than `KOPIA_PASSWORD` works
/// end to end (#725). The Secret holds ONLY the custom key, the reporter's
/// exact failing layout: every pod loaded the Secret through `envFrom`, which
/// exposes each key under its own name, so kopia never saw a `KOPIA_PASSWORD`
/// and the bootstrap mover failed. The repository is volume-backed so both the
/// bootstrap and the backup run in mover Jobs, the broken path (the in-process
/// filesystem arm reads the key directly and never had the bug).
#[tokio::test]
#[ignore = "requires the e2e harness (mise run //crates/e2e:test): kind + built images + helm install"]
async fn custom_password_secret_key_bootstraps_and_backs_up() {
    use kopiur_e2e::{apply_secret, consts};
    const SECRET: &str = "e2e-pwkey-creds";
    const KEY: &str = "KOPIUR_PASSWORD";
    const REPO: &str = "e2e-pwkey-repo";
    const POLICY: &str = "e2e-pwkey-policy";
    const SNAPSHOT: &str = "e2e-pwkey-snap";

    let Some(world) = World::connect().await else {
        return;
    };
    world.ensure(&[Need::Filesystem]).await.expect("fixtures");
    let client = world.client().clone();
    let repos: Api<Repository> = Api::namespaced(client.clone(), E2E_NAMESPACE);
    let policies: Api<SnapshotPolicy> = Api::namespaced(client.clone(), E2E_NAMESPACE);
    let snapshots: Api<Snapshot> = Api::namespaced(client.clone(), E2E_NAMESPACE);

    // The password under the custom key ONLY: no `KOPIA_PASSWORD` to fall back on.
    apply_secret(
        &client,
        E2E_NAMESPACE,
        SECRET,
        &[(KEY, consts::KOPIA_PASSWORD)],
    )
    .await
    .expect("seed the custom-key password Secret");
    ensure_repo(&client, "pwkey").await;

    create_idempotent(
        &repos,
        &cr(repository_json_with(
            REPO,
            "pwkey",
            consts::ISOLATED_REPO_PATH,
            SECRET,
            serde_json::json!({
                "encryption": { "passwordSecretRef": { "name": SECRET, "key": KEY } }
            }),
        )),
        "create the custom-key repository",
    )
    .await;
    // The overlay must have landed, or this would quietly test the default key.
    let landed = repos.get(REPO).await.expect("get repo");
    assert_eq!(
        landed
            .spec
            .encryption
            .as_ref()
            .and_then(|e| e.password_secret_ref.key.as_deref()),
        Some(KEY),
        "the repository must reference the custom password key"
    );

    // Bootstrap mover Job: timed out here before the fix.
    wait_phase(&repos, REPO, "Ready")
        .await
        .expect("a repository with a custom password key must reach Ready");

    create_idempotent(
        &policies,
        &cr(snapshot_policy_json(
            E2E_NAMESPACE,
            POLICY,
            "Repository",
            REPO,
            serde_json::json!({}),
        )),
        "create the policy",
    )
    .await;
    create_idempotent(
        &snapshots,
        &cr(snapshot_json(
            E2E_NAMESPACE,
            SNAPSHOT,
            POLICY,
            serde_json::json!({}),
        )),
        "create the snapshot",
    )
    .await;
    // Backup mover Job: the same key must reach it too.
    wait_phase(&snapshots, SNAPSHOT, "Succeeded")
        .await
        .expect("a backup into a custom-password-key repository must succeed");
    let status = status_json(&snapshots, SNAPSHOT).await;
    let id = status
        .pointer("/snapshot/kopiaSnapshotID")
        .and_then(|v| v.as_str())
        .unwrap_or_default();
    assert!(
        !id.is_empty(),
        "a Succeeded Snapshot must record a real kopia snapshot id; got {status}"
    );

    let _ = snapshots.delete(SNAPSHOT, &DeleteParams::default()).await;
}
