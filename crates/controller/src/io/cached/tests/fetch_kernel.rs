use super::*;

/// Prime a context's SnapshotPolicy store with `objs` and mark it synced.
fn prime_config_store(ctx: &Context, objs: Vec<SnapshotPolicy>, synced: bool) {
    let (store, mut writer) = kube::runtime::reflector::store::<SnapshotPolicy>();
    for o in objs {
        writer.apply_watcher_event(&watcher::Event::Apply(o));
    }
    // Leak the writer so the store stays alive for reads (test-only).
    std::mem::forget(writer);
    ctx.config_store.set(store).ok();
    ctx.config_synced.store(synced, Ordering::Release);
}

#[tokio::test]
async fn fetch_policy_store_hit_makes_no_http_request() {
    let log = Arc::new(Mutex::new(Vec::new()));
    // Any HTTP request would 404 — the object exists ONLY in the store.
    let client = logging_client(log.clone(), StatusCode::NOT_FOUND, not_found_body());
    let ctx = Context::test_context(client);
    prime_config_store(&ctx, vec![policy("team-a", "pg")], true);

    let got = fetch_policy(&ctx, "team-a", "pg").await.unwrap();
    assert_eq!(got.expect("hit").name_any(), "pg");
    assert!(
        log.lock().unwrap().is_empty(),
        "a primed-store hit must not touch the API server, got {:?}",
        log.lock().unwrap()
    );
}

#[tokio::test]
async fn fetch_policy_store_miss_is_live_confirmed() {
    let log = Arc::new(Mutex::new(Vec::new()));
    // The store is synced but does NOT contain the object; the live GET
    // returns it (a reflector lag scenario) — the kernel must trust live.
    let client = logging_client(log.clone(), StatusCode::OK, policy_json("team-a", "new"));
    let ctx = Context::test_context(client);
    prime_config_store(&ctx, vec![policy("team-a", "other")], true);

    let got = fetch_policy(&ctx, "team-a", "new").await.unwrap();
    assert_eq!(got.expect("live hit").name_any(), "new");
    assert_eq!(
        log.lock().unwrap().len(),
        1,
        "a store MISS must be live-confirmed with exactly one GET"
    );
}

#[tokio::test]
async fn fetch_policy_absent_everywhere_is_confirmed_none() {
    let log = Arc::new(Mutex::new(Vec::new()));
    let client = logging_client(log.clone(), StatusCode::NOT_FOUND, not_found_body());
    let ctx = Context::test_context(client);
    prime_config_store(&ctx, vec![], true);

    let got = fetch_policy(&ctx, "team-a", "gone").await.unwrap();
    assert!(got.is_none());
    assert_eq!(
        log.lock().unwrap().len(),
        1,
        "None must always mean a live-confirmed 404, never a bare store miss"
    );
}

#[tokio::test]
async fn fetch_policy_unsynced_store_goes_live_even_on_would_be_hit() {
    let log = Arc::new(Mutex::new(Vec::new()));
    let client = logging_client(log.clone(), StatusCode::OK, policy_json("team-a", "pg"));
    let ctx = Context::test_context(client);
    // Object IS in the store, but the synced flag never flipped: a cold
    // cache must not be consulted at all.
    prime_config_store(&ctx, vec![policy("team-a", "pg")], false);

    let got = fetch_policy(&ctx, "team-a", "pg").await.unwrap();
    assert!(got.is_some());
    assert_eq!(
        log.lock().unwrap().len(),
        1,
        "an unsynced store must fall through to a live GET"
    );
}

#[tokio::test]
async fn fetch_policy_namespace_is_part_of_the_store_key() {
    // C4 guard at the point-read level: a same-named policy in ANOTHER
    // namespace must not satisfy this namespace's read — the miss goes
    // live and the live 404 is authoritative.
    let log = Arc::new(Mutex::new(Vec::new()));
    let client = logging_client(log.clone(), StatusCode::NOT_FOUND, not_found_body());
    let ctx = Context::test_context(client);
    prime_config_store(&ctx, vec![policy("team-b", "pg")], true);

    let got = fetch_policy(&ctx, "team-a", "pg").await.unwrap();
    assert!(got.is_none(), "cross-namespace store row must not hit");
    assert_eq!(log.lock().unwrap().len(), 1);
}

#[tokio::test]
async fn fetch_repository_store_hit_makes_no_http_request() {
    let log = Arc::new(Mutex::new(Vec::new()));
    let client = logging_client(log.clone(), StatusCode::NOT_FOUND, not_found_body());
    let ctx = Context::test_context(client);
    prime_repo_store(&ctx, vec![repository("team-a", "nas", Some("Ready"))], true);

    let got = fetch_repository(&ctx, "team-a", "nas").await.unwrap();
    assert!(got.is_some());
    assert!(log.lock().unwrap().is_empty());
}

#[tokio::test]
async fn fetch_cluster_repository_unset_store_falls_through_live() {
    // A namespaced install never publishes crepo_store: the read must go
    // live (where real RBAC yields the honest 403/404), never "missing".
    let log = Arc::new(Mutex::new(Vec::new()));
    let client = logging_client(log.clone(), StatusCode::NOT_FOUND, not_found_body());
    let ctx = Context::test_context(client);

    let got = fetch_cluster_repository(&ctx, "shared").await.unwrap();
    assert!(got.is_none());
    assert_eq!(log.lock().unwrap().len(), 1, "unset store must read live");
}

#[tokio::test]
async fn fetch_cached_generic_kernel_hits_synced_store_and_live_confirms_otherwise() {
    use std::sync::atomic::AtomicBool;
    let (store, mut writer) = kube::runtime::reflector::store::<Repository>();
    writer.apply_watcher_event(&watcher::Event::Apply(repository("team-a", "nas", None)));
    let log = Arc::new(Mutex::new(Vec::new()));
    let client = logging_client(log.clone(), StatusCode::NOT_FOUND, not_found_body());
    let api = || Api::<Repository>::namespaced(client.clone(), "team-a");
    let oref = || ObjectRef::new("nas").within("team-a");

    // Published + synced: a hit, no HTTP.
    let synced = AtomicBool::new(true);
    let got = fetch_cached(Some(&store), &synced, oref(), api())
        .await
        .unwrap();
    assert_eq!(got.expect("hit").name_any(), "nas");
    assert!(log.lock().unwrap().is_empty());

    // Published but not synced: live, even though the row is there.
    let cold = AtomicBool::new(false);
    assert!(
        fetch_cached(Some(&store), &cold, oref(), api())
            .await
            .unwrap()
            .is_none()
    );
    // Unpublished store: live.
    assert!(
        fetch_cached(None, &synced, oref(), api())
            .await
            .unwrap()
            .is_none()
    );
    // Synced miss: live-confirmed.
    let miss = ObjectRef::new("gone").within("team-a");
    assert!(
        fetch_cached(Some(&store), &synced, miss, api())
            .await
            .unwrap()
            .is_none()
    );
    assert_eq!(log.lock().unwrap().len(), 3, "every non-hit reads live");
    drop(writer);
}
