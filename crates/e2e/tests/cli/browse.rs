//! `browse`: a server-side session and the `--local` transport.

use super::*;

/// Kill-on-drop guard for a background `kubectl port-forward`.
struct PortForward(std::process::Child);

impl Drop for PortForward {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

/// Spawn `kubectl port-forward` and wait until the local port accepts TCP.
fn port_forward(namespace: &str, target: &str, local: u16, remote: u16) -> PortForward {
    let child = std::process::Command::new("kubectl")
        .args([
            "-n",
            namespace,
            "port-forward",
            target,
            &format!("{local}:{remote}"),
        ])
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .spawn()
        .expect("spawn kubectl port-forward (kubectl is on PATH via mise)");
    let guard = PortForward(child);
    let deadline = std::time::Instant::now() + Duration::from_secs(30);
    loop {
        if std::net::TcpStream::connect(("127.0.0.1", local)).is_ok() {
            return guard;
        }
        assert!(
            std::time::Instant::now() < deadline,
            "port-forward to {target} never started accepting on 127.0.0.1:{local}"
        );
        std::thread::sleep(Duration::from_millis(250));
    }
}

/// M7: the snapshot data-plane — `ls`/`cat`/`download` through a warm
/// read-only in-cluster session pod, the structural read-only guard, `session
/// end` cleanup, and the `--local` transport with a workstation kopia binary.
#[tokio::test]
#[ignore = "requires the e2e harness (mise run //crates/e2e:test): kind + MinIO + built images + helm install"]
async fn cli_browse_session_and_local() {
    use k8s_openapi::api::batch::v1::Job;
    use k8s_openapi::api::core::v1::{ConfigMap, Pod};
    use kube::api::{Patch, PatchParams};

    let Some(world) = World::connect().await else {
        return;
    };
    world
        .ensure(&[Need::Minio, Need::Filesystem])
        .await
        .expect("provision MinIO + buckets + source PVC");
    let client = world.client().clone();
    ensure_cli_fixtures(&client).await;
    let snapshots: Api<Snapshot> = Api::namespaced(client.clone(), E2E_NAMESPACE);
    let repos: Api<Repository> = Api::namespaced(client.clone(), E2E_NAMESPACE);
    let jobs: Api<Job> = Api::namespaced(client.clone(), E2E_NAMESPACE);
    let cms: Api<ConfigMap> = Api::namespaced(client.clone(), E2E_NAMESPACE);
    let pods: Api<Pod> = Api::namespaced(client.clone(), E2E_NAMESPACE);

    const SESSION_SELECTOR: &str = "kopiur.home-operations.com/session=browse";

    // --- Rerun hygiene: fixed names + any leftover session Jobs (a previous
    // killed run leaves a warm session holding an OLD mover image).
    delete_and_wait_gone(&snapshots, "e2e-cli-browse-src").await;
    delete_and_wait_gone(&snapshots, "e2e-cli-localview-snap").await;
    delete_and_wait_gone(&repos, "e2e-cli-localview").await;
    for job in jobs
        .list(&ListParams::default().labels(SESSION_SELECTOR))
        .await
        .expect("list session jobs")
    {
        delete_and_wait_gone(&jobs, &job.metadata.name.clone().unwrap_or_default()).await;
    }
    let _ = std::fs::remove_file("/tmp/kopiur-e2e-b.txt");

    // --- a. A real snapshot of the seeded e2e-src content.
    let out = run_cli(&[
        "-n",
        E2E_NAMESPACE,
        "snapshot",
        "now",
        "--policy",
        POLICY,
        "--name",
        "e2e-cli-browse-src",
        "--wait",
        "--timeout",
        "5m",
    ]);
    assert!(out.success, "snapshot for browse failed: {}", out.stderr);

    // --- b. `ls` lists the seeded tree through a session pod it spawns itself.
    let out = run_cli(&["-n", E2E_NAMESPACE, "ls", "e2e-cli-browse-src"]);
    assert!(
        out.success,
        "ls failed: stdout={} stderr={}",
        out.stdout, out.stderr
    );
    assert!(out.stdout.contains("a.txt"), "{}", out.stdout);
    assert!(out.stdout.contains("sub"), "{}", out.stdout);
    let session_jobs = jobs
        .list(&ListParams::default().labels(SESSION_SELECTOR))
        .await
        .expect("list session jobs")
        .items;
    assert_eq!(
        session_jobs.len(),
        1,
        "ls must have created exactly one session Job"
    );
    let session_job = session_jobs[0].metadata.name.clone().unwrap();

    // --- c. Nested ls, exact cat bytes, download with byte-count verification.
    let out = run_cli(&["-n", E2E_NAMESPACE, "ls", "e2e-cli-browse-src", "sub"]);
    assert!(out.success, "ls sub failed: {}", out.stderr);
    assert!(out.stdout.contains("b.txt"), "{}", out.stdout);

    let out = run_cli(&["-n", E2E_NAMESPACE, "cat", "e2e-cli-browse-src", "a.txt"]);
    assert!(out.success, "cat failed: {}", out.stderr);
    assert!(
        out.stdout.contains("hello kopiur e2e"),
        "cat must stream the exact seeded bytes: {:?}",
        out.stdout
    );

    let out = run_cli(&[
        "-n",
        E2E_NAMESPACE,
        "download",
        "e2e-cli-browse-src",
        "sub/b.txt",
        "/tmp/kopiur-e2e-b.txt",
    ]);
    assert!(out.success, "download failed: {}", out.stderr);
    assert!(out.stdout.contains("wrote"), "{}", out.stdout);
    let downloaded =
        std::fs::read_to_string("/tmp/kopiur-e2e-b.txt").expect("downloaded file exists");
    assert!(
        downloaded.contains("nested data"),
        "downloaded bytes: {downloaded:?}"
    );

    // --- d. Read-only guard: a mutating kopia verb exec'd into the session pod
    // must FAIL — the session connected with `--readonly`, so the repository
    // config itself refuses writes (an anti-footgun, not the security boundary;
    // the boundary is the RBAC needed to exec at all).
    let session_pod = pods
        .list(&ListParams::default().labels(&format!("batch.kubernetes.io/job-name={session_job}")))
        .await
        .expect("list session pods")
        .items
        .first()
        .and_then(|p| p.metadata.name.clone())
        .expect("the warm session has a pod");
    // A REAL, grammatically-valid delete of an existing snapshot id (verified
    // against kopia 0.23: `snapshot delete <id> --delete`; there is no --all
    // flag) — the readonly connect must refuse it at the storage layer
    // ("storage is read-only").
    let kopia_id = snapshots
        .get("e2e-cli-browse-src")
        .await
        .expect("browse-src snapshot")
        .status
        .as_ref()
        .and_then(|s| s.snapshot.as_ref())
        .map(|i| i.kopia_snapshot_id.clone())
        .expect("kopia id pinned");
    let exec = std::process::Command::new("kubectl")
        .args([
            "-n",
            E2E_NAMESPACE,
            "exec",
            &session_pod,
            "--",
            "/usr/local/bin/kopia",
            "snapshot",
            "delete",
            &kopia_id,
            "--delete",
        ])
        .output()
        .expect("kubectl exec runs");
    let combined = format!(
        "{}{}",
        String::from_utf8_lossy(&exec.stdout),
        String::from_utf8_lossy(&exec.stderr)
    )
    .to_lowercase();
    assert!(
        !exec.status.success(),
        "a mutating kopia verb must fail in the read-only session: {combined}"
    );
    assert!(
        combined.contains("read-only") || combined.contains("readonly"),
        "the failure must come from the read-only connect: {combined}"
    );

    // The read-only failure must not have broken the warm session for reads.
    let out = run_cli(&["-n", E2E_NAMESPACE, "ls", "e2e-cli-browse-src"]);
    assert!(out.success, "warm-session ls failed: {}", out.stderr);

    // --- e. `session end` deletes the Job and its work-spec ConfigMap.
    let out = run_cli(&["-n", E2E_NAMESPACE, "session", "end", "e2e-cli-browse-src"]);
    assert!(out.success, "session end failed: {}", out.stderr);
    assert!(out.stdout.contains("ended"), "{}", out.stdout);
    wait_until(
        "session Job deleted",
        default_timeout(),
        poll_interval(),
        || async { Ok(jobs.get_opt(&session_job).await?.is_none().then_some(())) },
    )
    .await
    .expect("session Job should be deleted");
    wait_until(
        "session ConfigMap deleted",
        default_timeout(),
        poll_interval(),
        || async { Ok(cms.get_opt(&session_job).await?.is_none().then_some(())) },
    )
    .await
    .expect("session ConfigMap should be deleted");

    // Ending an already-ended session is a friendly no-op, exit 0.
    let out = run_cli(&["-n", E2E_NAMESPACE, "session", "end", "e2e-cli-browse-src"]);
    assert!(out.success, "no-op session end must exit 0: {}", out.stderr);
    assert!(out.stdout.contains("nothing to end"), "{}", out.stdout);

    // --- f. The --local transport: a workstation kopia binary (mise pins
    // kopia on PATH for the harness) reads the SAME bucket through a
    // port-forward.
    //
    // HONEST LIMITATION: the in-cluster operator cannot reach the host-only
    // `localhost:9100` endpoint, so a Repository pointing at the port-forward
    // can never bootstrap/scan in-cluster. The "localview" Repository is
    // therefore created SUSPENDED (never reconciled), and the discovered-style
    // Snapshot it would have materialized is staged by the test: ownerRef to
    // the repository + the real kopia id pinned into status — exactly the
    // shape the catalog scan produces. The CLI's --local path (resolve →
    // ownerRef repo → fetch Secrets → local read-only connect → walk → cat)
    // is exercised end-to-end against the real bucket.
    let _pf = port_forward(E2E_NAMESPACE, "svc/minio", 9100, 9000);

    let localview = serde_json::json!({
        "apiVersion": "kopiur.home-operations.com/v1alpha1",
        "kind": "Repository",
        "metadata": { "name": "e2e-cli-localview", "namespace": E2E_NAMESPACE },
        "spec": {
            "backend": { "s3": {
                "bucket": BUCKET,
                "endpoint": "localhost:9100",
                "region": "us-east-1",
                "tls": { "disableTls": true },
                "auth": { "secretRef": { "name": S3_CREDS, "namespace": E2E_NAMESPACE } }
            }},
            "encryption": {
                "passwordSecretRef": { "name": S3_CREDS, "key": "KOPIA_PASSWORD" }
            },
            // Adopt the existing repository; never create a second one.
            "create": { "enabled": false },
            "suspend": true
        }
    });
    let created_repo = repos
        .create(&PostParams::default(), &cr(localview))
        .await
        .expect("create localview repository");
    let repo_uid = created_repo.metadata.uid.clone().expect("repo uid");

    // The kopia id + identity the catalog scan would have discovered — taken
    // from the REAL snapshot of the same bucket.
    let src = snapshots
        .get("e2e-cli-browse-src")
        .await
        .expect("browse-src snapshot");
    let src_status = serde_json::to_value(src.status.as_ref().expect("status")).unwrap();
    let kopia_id = src_status["snapshot"]["kopiaSnapshotID"]
        .as_str()
        .expect("kopia id pinned")
        .to_string();

    let synthetic = serde_json::json!({
        "apiVersion": "kopiur.home-operations.com/v1alpha1",
        "kind": "Snapshot",
        "metadata": {
            "name": "e2e-cli-localview-snap",
            "namespace": E2E_NAMESPACE,
            // The discovered origin label keeps the controller in catalog-row
            // mode (never spawns a Job, deletionPolicy forced Retain — so
            // deleting this CR can never delete the shared kopia snapshot).
            "labels": { "kopiur.home-operations.com/origin": "discovered" },
            "ownerReferences": [{
                "apiVersion": "kopiur.home-operations.com/v1alpha1",
                "kind": "Repository",
                "name": "e2e-cli-localview",
                "uid": repo_uid,
                "controller": true
            }]
        },
        "spec": {}
    });
    snapshots
        .create(&PostParams::default(), &cr(synthetic))
        .await
        .expect("create synthetic discovered snapshot");
    snapshots
        .patch_status(
            "e2e-cli-localview-snap",
            &PatchParams::default(),
            &Patch::Merge(serde_json::json!({
                "status": {
                    "origin": "discovered",
                    "snapshot": {
                        "kopiaSnapshotID": kopia_id,
                        "identity": src_status["snapshot"]["identity"]
                    }
                }
            })),
        )
        .await
        .expect("pin the kopia id into the synthetic snapshot's status");

    let out = run_cli(&[
        "-n",
        E2E_NAMESPACE,
        "cat",
        "e2e-cli-localview-snap",
        "a.txt",
        "--local",
    ]);
    assert!(
        out.success,
        "--local cat failed: stdout={} stderr={}",
        out.stdout, out.stderr
    );
    assert!(
        out.stdout.contains("hello kopiur e2e"),
        "--local must stream the exact seeded bytes: {:?}",
        out.stdout
    );

    // --local must not have spawned any session Job.
    let after_local = jobs
        .list(&ListParams::default().labels(SESSION_SELECTOR))
        .await
        .expect("list session jobs")
        .items;
    assert!(
        after_local.is_empty(),
        "--local must not create session Jobs: {:?}",
        after_local
            .iter()
            .map(|j| j.metadata.name.clone())
            .collect::<Vec<_>>()
    );

    // Cleanup: the synthetic snapshot (Retain — never touches the repo) and
    // the localview repository.
    delete_and_wait_gone(&snapshots, "e2e-cli-localview-snap").await;
    delete_and_wait_gone(&repos, "e2e-cli-localview").await;
}
