use super::*;

/// Logs `"<METHOD> <path>"` per request and answers every one with
/// `status` + `body`.
fn logging_client(
    log: std::sync::Arc<std::sync::Mutex<Vec<String>>>,
    status: StatusCode,
    body: serde_json::Value,
) -> kube::Client {
    let body = std::sync::Arc::new(body);
    let svc = tower::service_fn(move |req: Request<Body>| {
        let log = log.clone();
        let body = body.clone();
        async move {
            log.lock()
                .unwrap()
                .push(format!("{} {}", req.method(), req.uri().path()));
            Ok::<_, std::convert::Infallible>(
                Response::builder()
                    .status(status)
                    .header("content-type", "application/json")
                    .body(Body::from(serde_json::to_vec(&*body).unwrap()))
                    .unwrap(),
            )
        }
    });
    kube::Client::new(svc, "default")
}

fn not_found_body() -> serde_json::Value {
    serde_json::json!({
        "kind": "Status", "apiVersion": "v1", "status": "Failure",
        "reason": "NotFound", "code": 404,
    })
}

fn prime_snapshot_store(ctx: &Context, objs: Vec<Snapshot>, synced: bool) {
    use std::sync::atomic::Ordering;
    let (store, mut writer) = kube::runtime::reflector::store::<Snapshot>();
    for o in objs {
        writer.apply_watcher_event(&kube::runtime::watcher::Event::Apply(o));
    }
    std::mem::forget(writer);
    ctx.snapshot_store.set(store).ok();
    ctx.snapshot_synced.store(synced, Ordering::Release);
}

/// A discovered-origin store row for `repo_uid` living in `ns`.
fn discovered_row(ns: &str, name: &str, repo_uid: &str, id: &str) -> Snapshot {
    let mut b = succeeded_backup(name, at(2026, 5, 20));
    b.metadata.namespace = Some(ns.into());
    let mut labels = BTreeMap::new();
    labels.insert(
        crate::consts::ORIGIN_LABEL.to_string(),
        Origin::Discovered.label_value().to_string(),
    );
    labels.insert(
        crate::consts::REPOSITORY_UID_LABEL.to_string(),
        repo_uid.to_string(),
    );
    b.metadata.labels = Some(labels);
    if let Some(s) = b.status.as_mut() {
        s.phase = Some(SnapshotPhase::Discovered);
        s.origin = Some(Origin::Discovered);
        if let Some(i) = s.snapshot.as_mut() {
            i.kopia_snapshot_id = id.into();
        }
    }
    b
}

/// The adoption enumeration is INSTALL-SCOPE-WIDE by design: candidates in
/// every namespace the store covers count (no namespace filter — matching
/// the live `origin=discovered,repository-uid=<uid>` LIST), while another
/// repository's rows never leak in. Served with zero HTTP when synced.
#[tokio::test]
async fn adoption_candidates_served_scope_wide_from_the_store_without_http() {
    let log = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
    let client = logging_client(log.clone(), StatusCode::NOT_FOUND, not_found_body());
    let ctx = Context::test_context(client);
    prime_snapshot_store(
        &ctx,
        vec![
            discovered_row("ns-a", "disc-a", "repo-1", "id-a"),
            discovered_row("ns-b", "disc-b", "repo-1", "id-b"),
            // Another repository's discovered row: filtered by the uid label.
            discovered_row("ns-a", "disc-other", "repo-2", "id-c"),
            // This policy's own child (no discovered labels): never a candidate.
            succeeded_backup("own-child", at(2026, 5, 21)),
        ],
        true,
    );

    let mut got: Vec<String> = list_adoption_candidates(&ctx, "repo-1")
        .await
        .unwrap()
        .into_iter()
        .map(|c| format!("{}/{}", c.namespace, c.name))
        .collect();
    got.sort();
    assert_eq!(got, vec!["ns-a/disc-a", "ns-b/disc-b"]);
    assert!(
        log.lock().unwrap().is_empty(),
        "a synced store must serve adoption candidates with zero HTTP, got {:?}",
        log.lock().unwrap()
    );
}

/// R2: an unset (or unsynced) store falls back to the live LIST — never
/// "no candidates".
#[tokio::test]
async fn adoption_candidates_fall_back_to_live_list_when_store_cold() {
    let log = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
    let row =
        serde_json::to_value(discovered_row("ns-a", "disc-live", "repo-1", "id-live")).unwrap();
    let list = serde_json::json!({
        "apiVersion": crate::consts::API_VERSION,
        "kind": "SnapshotList",
        "metadata": {},
        "items": [row],
    });
    let client = logging_client(log.clone(), StatusCode::OK, list);
    let ctx = Context::test_context(client);
    // Store present but NOT synced: must go live, same as unset.
    prime_snapshot_store(
        &ctx,
        vec![discovered_row("ns-a", "disc-cached", "repo-1", "id-cached")],
        false,
    );

    let got = list_adoption_candidates(&ctx, "repo-1").await.unwrap();
    assert_eq!(got.len(), 1);
    assert_eq!(got[0].name, "disc-live", "served live, not cached");
    assert_eq!(log.lock().unwrap().len(), 1, "exactly one live LIST");
}

/// C6: a store-derived candidate whose discovered row vanished must be
/// live-verified and SKIPPED — never created as a phantom restore point.
/// The guard is one GET in the candidate's own namespace; no create fires.
#[tokio::test]
async fn execute_adoptions_skips_a_vanished_candidate_without_creating() {
    let log = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
    let client = logging_client(log.clone(), StatusCode::NOT_FOUND, not_found_body());
    let ctx = Context::test_context(client);
    let config: SnapshotPolicy = serde_json::from_value(serde_json::json!({
        "apiVersion": crate::consts::API_VERSION,
        "kind": "SnapshotPolicy",
        "metadata": { "name": "pol", "namespace": "team-a", "uid": "uid-pol" },
        "spec": { "repository": { "name": "repo" } },
    }))
    .unwrap();
    let rref = kopiur_api::common::RepositoryRef {
        kind: kopiur_api::common::RepositoryKind::Repository,
        name: "repo".into(),
        namespace: None,
    };
    let candidate = crate::adoption::AdoptionCandidate {
        namespace: "disc-ns".into(),
        name: "vanished".into(),
        snapshot_id: "id-x".into(),
        identity: ResolvedIdentity {
            username: "u".into(),
            hostname: "h".into(),
            source_path: Some("/d".into()),
        },
        timing: None,
        stats: None,
        pinned: false,
        recorded: None,
        description: None,
    };

    let adopted = execute_adoptions(&ctx, &config, "team-a", "uid-repo", &rref, &[candidate])
        .await
        .unwrap();
    assert_eq!(adopted, 0, "a vanished candidate must not count as adopted");
    let requests = log.lock().unwrap().clone();
    assert_eq!(
        requests.len(),
        1,
        "exactly the one live verify GET, got {requests:?}"
    );
    assert!(
        requests[0].starts_with("GET ") && requests[0].contains("/namespaces/disc-ns/"),
        "the verify GET happens in the candidate's own namespace: {requests:?}"
    );
    assert!(
        !requests.iter().any(|r| r.starts_with("POST ")),
        "no adopted-row create may fire for a vanished candidate: {requests:?}"
    );
}
