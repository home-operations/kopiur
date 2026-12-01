use super::*;

// --- repository_availability_cached over the kernel ---------------------

/// A `Repository` fixture with a phase and an explicit `spec.suspend`.
fn repository_suspended(ns: &str, name: &str, phase: Option<&str>) -> Repository {
    let mut v = repository_json(ns, name, phase);
    v["spec"]["suspend"] = serde_json::json!(true);
    serde_json::from_value(v).expect("valid Repository fixture")
}

fn prime_crepo_store(ctx: &Context, objs: Vec<ClusterRepository>, synced: bool) {
    let (store, mut writer) = kube::runtime::reflector::store::<ClusterRepository>();
    for o in objs {
        writer.apply_watcher_event(&watcher::Event::Apply(o));
    }
    std::mem::forget(writer);
    ctx.crepo_store.set(store).ok();
    ctx.crepo_synced.store(synced, Ordering::Release);
}

#[test]
fn suspend_wins_over_every_readiness_verdict() {
    use RepositoryAvailability as A;
    // #689: `suspend` leaves `status.phase` untouched, so a suspended
    // repository can still read `Ready` — it must still be Suspended.
    assert_eq!(A::decide(true, true), A::Suspended);
    assert_eq!(A::decide(true, false), A::Suspended);
    assert_eq!(A::decide(false, true), A::Available);
    assert_eq!(A::decide(false, false), A::NotReady);
}

#[test]
fn the_suspended_message_names_the_repository_kind_and_the_fix() {
    let ns = RepositoryRef {
        kind: kopiur_api::common::RepositoryKind::Repository,
        name: "nas".into(),
        namespace: None,
    };
    let msg = repository_suspended_message(&ns, "apps");
    assert!(msg.contains("Repository/apps/nas"), "{msg}");
    assert!(msg.contains("spec.suspend: false"), "{msg}");
    assert!(msg.contains("resumes"), "{msg}");
    let cluster = RepositoryRef {
        kind: kopiur_api::common::RepositoryKind::ClusterRepository,
        name: "shared".into(),
        namespace: None,
    };
    let msg = repository_suspended_message(&cluster, "apps");
    assert!(msg.contains("ClusterRepository/shared"), "{msg}");
}

#[tokio::test]
async fn repository_availability_cached_reads_phase_and_suspend_from_the_store() {
    let log = Arc::new(Mutex::new(Vec::new()));
    let client = logging_client(log.clone(), StatusCode::NOT_FOUND, not_found_body());
    let ctx = Context::test_context(client);
    prime_repo_store(
        &ctx,
        vec![
            repository("team-a", "ready", Some("Ready")),
            repository("team-a", "cold", Some("Initializing")),
            repository("team-a", "bare", None),
            // #689: Ready phase, but suspended — the exact reported shape.
            repository_suspended("team-a", "paused", Some("Ready")),
            repository_suspended("team-a", "paused-cold", Some("Initializing")),
        ],
        true,
    );

    let rref = |name: &str| RepositoryRef {
        kind: kopiur_api::common::RepositoryKind::Repository,
        name: name.into(),
        namespace: None,
    };
    let avail = |name: &str| {
        let ctx = &ctx;
        let rref = rref(name);
        async move {
            repository_availability_cached(ctx, &rref, "team-a")
                .await
                .unwrap()
        }
    };
    assert_eq!(avail("ready").await, RepositoryAvailability::Available);
    assert_eq!(avail("cold").await, RepositoryAvailability::NotReady);
    assert_eq!(avail("bare").await, RepositoryAvailability::NotReady);
    assert_eq!(avail("paused").await, RepositoryAvailability::Suspended);
    assert_eq!(
        avail("paused-cold").await,
        RepositoryAvailability::Suspended
    );
    assert!(log.lock().unwrap().is_empty(), "all served from cache");
    // Absent repository: live-confirmed MissingDependency, same shape as
    // the live `repository_ready`.
    let err = repository_availability_cached(&ctx, &rref("gone"), "team-a")
        .await
        .unwrap_err();
    assert!(
        matches!(err, Error::MissingDependency(ref m) if m.contains("Repository team-a/gone")),
        "got {err:?}"
    );
}

/// #689 was reported against a `ClusterRepository`: the cluster arm must
/// honor `suspend` exactly like the namespaced arm.
#[tokio::test]
async fn repository_availability_cached_honors_cluster_repository_suspend() {
    let log = Arc::new(Mutex::new(Vec::new()));
    let client = logging_client(log.clone(), StatusCode::NOT_FOUND, not_found_body());
    let ctx = Context::test_context(client);
    prime_crepo_store(
        &ctx,
        vec![
            cluster_repository("shared", Some("Ready"), false),
            cluster_repository("paused", Some("Ready"), true),
            cluster_repository("cold", Some("Initializing"), false),
        ],
        true,
    );
    let rref = |name: &str| RepositoryRef {
        kind: kopiur_api::common::RepositoryKind::ClusterRepository,
        name: name.into(),
        namespace: None,
    };
    for (name, want) in [
        ("shared", RepositoryAvailability::Available),
        ("paused", RepositoryAvailability::Suspended),
        ("cold", RepositoryAvailability::NotReady),
    ] {
        assert_eq!(
            repository_availability_cached(&ctx, &rref(name), "team-a")
                .await
                .unwrap(),
            want,
            "{name}"
        );
        assert_eq!(
            repository_maintainable_cached(&ctx, &rref(name), "team-a")
                .await
                .unwrap(),
            want,
            "maintenance gate, {name}"
        );
    }
    assert!(log.lock().unwrap().is_empty(), "all served from cache");
}

// --- repository_maintainable_cached: the #413 maintenance gate ----------

/// A Repository fixture with an arbitrary status body (the readiness
/// fixture above only sets `phase`; the maintenance gate also reads
/// `uniqueId` and `conditions`).
fn repository_with_status(ns: &str, name: &str, status: serde_json::Value) -> Repository {
    let mut v = repository_json(ns, name, None);
    v["status"] = status;
    serde_json::from_value(v).expect("valid Repository fixture")
}

fn backend_reachable_false(reason: &str) -> serde_json::Value {
    serde_json::json!([{
        "type": "BackendReachable",
        "status": "False",
        "reason": reason,
        "message": "m",
        "lastTransitionTime": "2026-08-27T00:00:00Z",
    }])
}

#[tokio::test]
async fn repository_maintainable_cached_reads_the_gate_inputs_from_the_store() {
    // #413 maintenance deadlock: Degraded-because-slow must not withhold
    // the cure. The gate reads phase + uniqueId + conditions off the
    // cached CR — all from the store, zero HTTP.
    let log = Arc::new(Mutex::new(Vec::new()));
    let client = logging_client(log.clone(), StatusCode::NOT_FOUND, not_found_body());
    let ctx = Context::test_context(client);
    prime_repo_store(
        &ctx,
        vec![
            repository("team-a", "ready", Some("Ready")),
            repository("team-a", "cold", Some("Initializing")),
            // Degraded + bootstrapped, no BackendReachable=False: the
            // crash-loop / deadline-kill shape — maintenance proceeds.
            repository_with_status(
                "team-a",
                "slow",
                serde_json::json!({ "phase": "Degraded", "uniqueId": "u1" }),
            ),
            // Degraded + bootstrapped + CONFIRMED unreachable: deferred.
            repository_with_status(
                "team-a",
                "down",
                serde_json::json!({
                    "phase": "Degraded",
                    "uniqueId": "u2",
                    "conditions": backend_reachable_false("BackendUnreachable"),
                }),
            ),
            // Degraded but never bootstrapped: nothing to maintain.
            repository_with_status(
                "team-a",
                "unborn",
                serde_json::json!({ "phase": "Degraded" }),
            ),
        ],
        true,
    );

    let rref = |name: &str| RepositoryRef {
        kind: kopiur_api::common::RepositoryKind::Repository,
        name: name.into(),
        namespace: None,
    };
    let maintainable = |name: &str| {
        let ctx = &ctx;
        let rref = rref(name);
        async move {
            repository_maintainable_cached(ctx, &rref, "team-a")
                .await
                .unwrap()
                == RepositoryAvailability::Available
        }
    };
    assert!(maintainable("ready").await);
    assert!(!maintainable("cold").await);
    assert!(
        maintainable("slow").await,
        "#413: Degraded-because-slow gets maintenance"
    );
    assert!(
        !maintainable("down").await,
        "confirmed-unreachable stays deferred"
    );
    assert!(
        !maintainable("unborn").await,
        "never-bootstrapped stays deferred"
    );
    assert!(log.lock().unwrap().is_empty(), "all served from cache");
    // Absent repository: same MissingDependency shape as the readiness gate.
    let err = repository_maintainable_cached(&ctx, &rref("gone"), "team-a")
        .await
        .unwrap_err();
    assert!(
        matches!(err, Error::MissingDependency(ref m) if m.contains("Repository team-a/gone")),
        "got {err:?}"
    );
}
