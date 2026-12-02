//! A stream backup restores byte-identical, and its content never leaks.

use super::*;

/// A distinctive payload: if any of it reaches a log, an Event, or a status field,
/// the leak test finds it. Deliberately unlike anything the operator prints itself.
const SENTINEL: &str = "KOPIUR-STREAM-SENTINEL-8f3a1c9e-payload-line";

/// One line of bulk filler (63 chars + newline = 64 bytes).
const BULK_LINE: &str = "kopiur-stream-bulk-filler-line-0123456789abcdef0123456789abcdef";
/// Enough lines to exceed the exec stdin's first burst by a wide margin (~4 MiB).
///
/// Load-bearing. A `streamExec` restore whose consumer is not wrapped to hold stdin
/// open is SILENTLY TRUNCATED by Kubernetes exec — measured at 131,072 bytes of an
/// 8 MiB payload, with the write reporting success. A single-line fixture fits in
/// the first burst and passes anyway, so the payload must be big enough that a
/// truncated restore cannot possibly satisfy the byte-count assertion below.
const BULK_LINES: usize = 65_536;

/// Acceptance 1 + 5: known bytes out, byte-identical bytes back in.
#[tokio::test]
#[ignore = "requires the e2e harness (mise run //crates/e2e:test): kind + built images + helm install"]
async fn stream_backup_and_restore_is_byte_identical() {
    let Some(world) = World::connect().await else {
        eprintln!("no cluster; skipping");
        return;
    };
    world
        .ensure(&[Need::Filesystem])
        .await
        .expect("fixtures ready");
    let client = world.client().clone();
    ensure_repo(&client, SUBPATH).await;
    annotate_namespace(&client, E2E_NAMESPACE, true).await;

    let repos: Api<Repository> = Api::namespaced(client.clone(), E2E_NAMESPACE);
    let _ = repos
        .create(
            &PostParams::default(),
            &cr(repository_json(REPO, SUBPATH, serde_json::json!({}))),
        )
        .await;
    wait_phase(&repos, REPO, "Ready")
        .await
        .expect("stream Repository should reach Ready");

    ensure_producer(&client, "stream-db").await;

    let policies: Api<SnapshotPolicy> = Api::namespaced(client.clone(), E2E_NAMESPACE);
    let _ = policies
        .create(
            &PostParams::default(),
            &cr(stream_policy_json(
                "stream-policy",
                REPO,
                "stream-db",
                // The sentinel line PLUS ~4 MiB of filler. The bulk is the point: a
                // one-line payload fits in the exec's first stdin burst and so
                // survives even when the restore is truncating, which is exactly how
                // the silent-truncation defect hid. See BULK_LINES.
                serde_json::json!([
                    "sh",
                    "-c",
                    format!(
                        "printf '%s\\n' '{SENTINEL}'; i=0; while [ $i -lt {BULK_LINES} ]; \
                         do printf '%s\\n' '{BULK_LINE}'; i=$((i+1)); done"
                    )
                ]),
                "dump.sql",
            )),
        )
        .await;

    let snaps: Api<Snapshot> = Api::namespaced(client.clone(), E2E_NAMESPACE);
    let _ = snaps
        .create(
            &PostParams::default(),
            &cr(snapshot_json_unlabelled(
                E2E_NAMESPACE,
                "stream-snap",
                "stream-policy",
                serde_json::json!({}),
            )),
        )
        .await;
    wait_phase(&snaps, "stream-snap", "Succeeded")
        .await
        .expect("a stream Snapshot should succeed");

    // The snapshot must actually contain something — a Succeeded phase over an empty
    // capture is precisely the failure this test exists to catch.
    let got = snaps.get("stream-snap").await.expect("snapshot");
    let stats = got.status.as_ref().and_then(|s| s.stats.as_ref());
    assert_eq!(
        stats.and_then(|s| s.files_new),
        Some(1),
        "a stream snapshot stores exactly one virtual file (files_new): {:#?}",
        got.status
    );
    let identity = got
        .status
        .as_ref()
        .and_then(|s| s.snapshot.as_ref())
        .map(|s| s.identity.clone())
        .expect("recorded identity");
    assert_eq!(
        identity.source_path.as_deref(),
        Some("/stream/dump.sql"),
        "a stream source records /stream/<fileName>, distinct from /pvc/<name>"
    );

    // Restore it back into a second pod and read what arrived.
    ensure_producer(&client, "stream-target").await;
    let restores: Api<Restore> = Api::namespaced(client.clone(), E2E_NAMESPACE);
    let restore = serde_json::json!({
        "apiVersion": "kopiur.home-operations.com/v1alpha1",
        "kind": "Restore",
        "metadata": { "name": "stream-restore", "namespace": E2E_NAMESPACE },
        "spec": {
            "repository": { "kind": "Repository", "name": REPO },
            "source": { "snapshotRef": { "name": "stream-snap" } },
            "target": { "streamExec": {
                "fileName": "dump.sql",
                "workloadExec": {
                    "podSelector": { "matchLabels": { "app": "stream-target" } },
                    "container": "db",
                    // Write stdin to a file we can then read back out of the pod.
                    "command": ["sh", "-c", "cat > /tmp/restored.sql"],
                    "timeout": "5m"
                }
            }}
        }
    });
    let _ = restores.create(&PostParams::default(), &cr(restore)).await;
    wait_phase(&restores, "stream-restore", "Completed")
        .await
        .expect("a streamExec restore should complete");

    // Byte-identity, proved by reading the file the restore wrote INSIDE the pod.
    let pods: Api<Pod> = Api::namespaced(client.clone(), E2E_NAMESPACE);
    let mut buf = Vec::new();
    {
        use tokio::io::AsyncReadExt;
        let mut attached = pods
            .exec(
                "stream-target",
                vec!["cat", "/tmp/restored.sql"],
                &kube::api::AttachParams::default()
                    .container("db")
                    .stdout(true)
                    .stderr(false),
            )
            .await
            .expect("exec into the restore target");
        if let Some(mut out) = attached.stdout() {
            let _ = out.read_to_end(&mut buf).await;
        }
    }
    let restored = String::from_utf8_lossy(&buf);
    let expected_len = SENTINEL.len() + 1 + BULK_LINES * (BULK_LINE.len() + 1);

    // BYTE COUNT FIRST, and it is the assertion that matters. A truncated restore
    // still starts with the sentinel, so checking only the first line passes while
    // the bulk is missing — which is precisely how the silent-truncation defect
    // survived. Compare lengths before content so the failure says how much arrived.
    assert_eq!(
        buf.len(),
        expected_len,
        "restored {} of {expected_len} bytes — a short read here means the exec \
         stdin truncated the stream, not that the content differs",
        buf.len()
    );
    assert!(
        restored.starts_with(SENTINEL),
        "the restored stream must begin with the sentinel line"
    );
    assert_eq!(
        restored.lines().count(),
        1 + BULK_LINES,
        "every produced line must arrive"
    );
    assert!(
        restored.lines().skip(1).all(|l| l == BULK_LINE),
        "every bulk line must arrive intact"
    );
}

/// Acceptance 4 — the dump must not leak into logs, Events, or CR status.
#[tokio::test]
#[ignore = "requires the e2e harness (mise run //crates/e2e:test): kind + built images + helm install"]
async fn stream_content_never_appears_in_logs_or_status() {
    let Some(world) = World::connect().await else {
        eprintln!("no cluster; skipping");
        return;
    };
    let client = world.client().clone();

    // Depends on the backup scenario having run in this shard.
    let snaps: Api<Snapshot> = Api::namespaced(client.clone(), E2E_NAMESPACE);
    let Some(got) = snaps.get_opt("stream-snap").await.ok().flatten() else {
        eprintln!("stream-snap absent; the backup scenario owns it — skipping");
        return;
    };

    // 1. CR status.
    let status = serde_json::to_string(&got.status).unwrap_or_default();
    assert!(
        !status.contains(SENTINEL),
        "the dump payload leaked into Snapshot.status: {status}"
    );

    // 2. Events on the Snapshot.
    let events: Api<k8s_openapi::api::core::v1::Event> =
        Api::namespaced(client.clone(), E2E_NAMESPACE);
    let listed = events.list(&ListParams::default()).await.expect("events");
    for e in listed.items {
        let blob = serde_json::to_string(&e).unwrap_or_default();
        assert!(
            !blob.contains(SENTINEL),
            "the dump payload leaked into an Event"
        );
    }

    // 3. Mover pod logs. The mover copies the bytes pipe-to-pipe, so none of them
    //    should ever have been written to its stdout.
    let pods: Api<Pod> = Api::namespaced(client.clone(), E2E_NAMESPACE);
    let mover_pods = pods
        .list(&ListParams::default().labels("app.kubernetes.io/component=mover"))
        .await
        .expect("list mover pods");
    for p in mover_pods.items {
        let name = p.name_any();
        if let Ok(logs) = pods.logs(&name, &LogParams::default()).await {
            assert!(
                !logs.contains(SENTINEL),
                "the dump payload leaked into mover pod {name}'s logs"
            );
        }
    }
}
