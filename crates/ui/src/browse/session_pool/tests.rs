use super::*;
use std::sync::atomic::AtomicU32;

use kopiur_telemetry::MetricsProvider;

fn metrics() -> Arc<UiMetrics> {
    Arc::new(UiMetrics::new(Arc::new(MetricsProvider::new(
        "kopiur-ui-test",
    ))))
}

fn limits(max_starts: usize, per_identity: usize, global: usize) -> SessionLimits {
    SessionLimits {
        ttl: Duration::from_secs(900),
        ready_timeout: Duration::from_secs(300),
        max_starts,
        max_exec_per_identity: per_identity,
        max_exec_global: global,
    }
}

fn key(namespace: &str, repo: &str) -> SessionKey {
    SessionKey {
        namespace: namespace.to_string(),
        kind: RepositoryKind::Repository,
        repo_namespace: Some(namespace.to_string()),
        repo_name: repo.to_string(),
    }
}

/// A session Job. `started` is `status.startTime` — the base
/// `activeDeadlineSeconds` is measured from, and therefore the only clock
/// [`session_expiry`] reads. `metadata.creationTimestamp` is set a minute
/// EARLIER on purpose: a fixture where the two coincide could not tell an
/// implementation reading the wrong one apart from the right one.
fn job(
    name: &str,
    namespace: &str,
    started: Option<&str>,
    active_deadline_seconds: Option<i64>,
) -> Job {
    let mut value = serde_json::json!({
        "apiVersion": "batch/v1",
        "kind": "Job",
        "metadata": { "name": name, "namespace": namespace },
        "spec": { "template": { "spec": { "containers": [], "restartPolicy": "Never" } } },
    });
    if let Some(started) = started {
        value["status"] = serde_json::json!({ "startTime": started });
        let created = chrono::DateTime::parse_from_rfc3339(started)
            .expect("the fixture's start time parses")
            - chrono::Duration::minutes(1);
        value["metadata"]["creationTimestamp"] =
            serde_json::json!(created.to_rfc3339_opts(chrono::SecondsFormat::Secs, true));
    }
    if let Some(deadline) = active_deadline_seconds {
        value["spec"]["activeDeadlineSeconds"] = serde_json::json!(deadline);
    }
    serde_json::from_value(value).expect("job fixture")
}

#[test]
fn a_session_key_hashes_and_compares_on_every_field() {
    use std::collections::HashSet;

    let base = key("media", "nas");
    let mut other_kind = base.clone();
    other_kind.kind = RepositoryKind::ClusterRepository;
    let mut other_ns = base.clone();
    other_ns.namespace = "other".to_string();
    let mut other_repo_ns = base.clone();
    other_repo_ns.repo_namespace = None;
    let mut other_name = base.clone();
    other_name.repo_name = "tank".to_string();

    let set: HashSet<SessionKey> = [
        base.clone(),
        base.clone(),
        other_kind,
        other_ns,
        other_repo_ns,
        other_name,
    ]
    .into_iter()
    .collect();
    assert_eq!(
        set.len(),
        5,
        "the duplicate collapses; every distinguishing field must not"
    );
}

#[tokio::test]
async fn concurrent_ensures_for_one_key_run_the_start_once() {
    // The behaviour the whole type exists for: ten clicks on one snapshot
    // must create one pod. The second caller is serialized behind the first
    // and then FINDS what the first made, so `work` runs once.
    let pool = Arc::new(SessionPool::new(limits(4, 4, 64)));
    let started = Arc::new(AtomicU32::new(0));
    let live = Arc::new(std::sync::Mutex::new(None::<u32>));

    let mut tasks = Vec::new();
    for _ in 0..8 {
        let pool = pool.clone();
        let started = started.clone();
        let live = live.clone();
        tasks.push(tokio::spawn(async move {
            pool.ensure::<u32, ApiError, _, _, _, _>(
                &key("media", "nas"),
                || async {
                    let found = *live.lock().expect("test lock");
                    Ok(found)
                },
                || async {
                    // A real start yields; without the key lock every task
                    // would be inside here at once.
                    tokio::task::yield_now().await;
                    let id = started.fetch_add(1, Ordering::SeqCst) + 1;
                    *live.lock().expect("test lock") = Some(id);
                    Ok(id)
                },
            )
            .await
            .expect("ensure")
        }));
    }

    let mut reused = 0;
    for task in tasks {
        let (id, was_reused) = task.await.expect("task");
        assert_eq!(
            id, 1,
            "every caller ends up on the one session that started"
        );
        reused += usize::from(was_reused);
    }
    assert_eq!(started.load(Ordering::SeqCst), 1, "one start, not eight");
    assert_eq!(reused, 7, "the other seven reused it");
}

#[tokio::test]
async fn different_keys_do_not_serialize_behind_each_other() {
    let pool = SessionPool::new(limits(4, 4, 64));
    let started = Arc::new(AtomicU32::new(0));

    for repo in ["nas", "tank"] {
        let started = started.clone();
        let (_id, reused) = pool
            .ensure::<u32, ApiError, _, _, _, _>(
                &key("media", repo),
                || async { Ok(None) },
                || async { Ok(started.fetch_add(1, Ordering::SeqCst) + 1) },
            )
            .await
            .expect("ensure");
        assert!(!reused, "{repo} had no session to reuse");
    }
    assert_eq!(
        started.load(Ordering::SeqCst),
        2,
        "two repositories are two sessions"
    );
}

#[tokio::test]
async fn an_ensure_error_does_not_wedge_the_key() {
    let pool = SessionPool::new(limits(1, 4, 64));
    let failed: Result<(u32, bool), ApiError> = pool
        .ensure(
            &key("media", "nas"),
            || async { Ok(None) },
            || async { Err(pool_closed("a deliberate test failure")) },
        )
        .await;
    assert!(failed.is_err());

    // The key lock and the single start permit must both have been released.
    let (id, reused) = pool
        .ensure::<u32, ApiError, _, _, _, _>(
            &key("media", "nas"),
            || async { Ok(None) },
            || async { Ok(7) },
        )
        .await
        .expect("the second attempt still runs");
    assert_eq!((id, reused), (7, false));
}

#[test]
fn the_exec_caps_refuse_with_429_and_recover_when_a_permit_drops() {
    let metrics = metrics();
    let pool = SessionPool::new(limits(4, 2, 3));

    let a1 = pool.exec_permit("alice", &metrics).expect("alice's first");
    let a2 = pool.exec_permit("alice", &metrics).expect("alice's second");

    let refused = pool
        .exec_permit("alice", &metrics)
        .expect_err("alice is at her cap");
    assert_eq!(refused.status(), 429);
    assert_eq!(refused.0.r#type, "urn:kopiur:problem:too-many-requests");
    assert!(refused.0.what.contains("alice"), "{:?}", refused.0.what);
    assert!(
        refused.0.fix.contains("KOPIUR_UI_MAX_EXEC_PER_IDENTITY"),
        "{:?}",
        refused.0.fix
    );

    // Another identity still has room until the global cap is reached.
    let b1 = pool.exec_permit("bob", &metrics).expect("bob's first");
    let global = pool
        .exec_permit("carol", &metrics)
        .expect_err("the global cap of 3 is full");
    assert_eq!(global.status(), 429);
    assert!(
        global.0.what.contains("kopiur-ui as a whole"),
        "{:?}",
        global.0.what
    );

    drop(a1);
    pool.exec_permit("alice", &metrics)
        .expect("a released permit restores capacity");
    drop((a2, b1));
}

#[test]
fn the_inflight_gauge_tracks_permits_taken_and_released() {
    let metrics = metrics();
    let pool = SessionPool::new(limits(4, 4, 8));

    let one = pool.exec_permit("alice", &metrics).expect("permit");
    assert_eq!(pool.exec_inflight.load(Ordering::SeqCst), 1);
    let two = pool.exec_permit("bob", &metrics).expect("permit");
    assert_eq!(pool.exec_inflight.load(Ordering::SeqCst), 2);
    drop(two);
    assert_eq!(pool.exec_inflight.load(Ordering::SeqCst), 1);
    drop(one);
    assert_eq!(pool.exec_inflight.load(Ordering::SeqCst), 0);
}

#[test]
fn idle_identity_semaphores_are_pruned_but_busy_ones_survive() {
    let metrics = metrics();
    let pool = SessionPool::new(limits(4, 4, 4096));

    let held = pool
        .exec_permit("alice", &metrics)
        .expect("alice keeps hers");
    for i in 0..(IDENTITY_SEMAPHORE_PRUNE_AT + 2) {
        drop(
            pool.exec_permit(&format!("user-{i}"), &metrics)
                .expect("permit"),
        );
    }

    let map = pool.lock_identities();
    assert!(
        map.len() <= IDENTITY_SEMAPHORE_PRUNE_AT + 1,
        "the sweep ran: {} entries",
        map.len()
    );
    assert!(
        map.contains_key("alice"),
        "an identity holding a permit is never swept"
    );
    drop(map);
    drop(held);
}

/// Deliberately not the defaults: a session publishes the caps this
/// deployment runs with.
fn test_limits() -> WireLimits {
    WireLimits {
        download_max_bytes: 7_000,
        manifest_max_bytes: 900,
    }
}

#[test]
fn session_info_expiry_comes_from_the_jobs_own_deadline() {
    // 1020s = a 900s TTL plus the 120s connect backstop `JobLimits` adds.
    let info = session_info(
        &job(
            "kopiur-browse-nas-0badc0de",
            "media",
            Some("2026-06-11T01:02:03Z"),
            Some(1020),
        ),
        true,
        test_limits(),
    );
    assert_eq!(info.namespace, "media");
    assert_eq!(info.job, "kopiur-browse-nas-0badc0de");
    assert!(info.reused);
    assert_eq!(info.pod, None);
    assert_eq!(info.expires_at.as_deref(), Some("2026-06-11T01:19:03Z"));

    // A session started with a SHORT ttl reports its own short expiry, even
    // though this process's configured TTL is 900s. Reading the expiry off
    // the running config instead is exactly the bug this pins: the SPA would
    // count down 15 minutes for a session that dies in two.
    let short = session_info(
        &job("j", "media", Some("2026-06-11T01:02:03Z"), Some(240)),
        true,
        test_limits(),
    );
    assert_eq!(short.expires_at.as_deref(), Some("2026-06-11T01:06:03Z"));

    // Missing either half is no expiry rather than a guess the SPA would
    // count down from. The `startTime`-absent row is the ORDINARY case, not
    // a malformed one: a Job the scheduler has not started yet has no
    // deadline running, and the fixture still carries a
    // `creationTimestamp`, so an implementation that fell back to it would
    // report a countdown that has not begun.
    for (started, deadline) in [
        (None, Some(1020)),
        (Some("2026-06-11T01:02:03Z"), None),
        (None, None),
    ] {
        let info = session_info(&job("j", "media", started, deadline), false, test_limits());
        assert_eq!(info.expires_at, None, "{started:?}/{deadline:?}");
        assert!(!info.reused);
    }

    // A Job created a minute before it started: the deadline runs from the
    // START, so the scheduling delay must NOT be counted against it.
    let scheduled_late: Job = serde_json::from_value(serde_json::json!({
        "apiVersion": "batch/v1",
        "kind": "Job",
        "metadata": {
            "name": "j",
            "namespace": "media",
            "creationTimestamp": "2026-06-11T01:00:00Z",
        },
        "spec": {
            "activeDeadlineSeconds": 1020,
            "template": { "spec": { "containers": [], "restartPolicy": "Never" } },
        },
        "status": { "startTime": "2026-06-11T01:02:03Z" },
    }))
    .expect("job fixture");
    assert_eq!(
        session_expiry(&scheduled_late).as_deref(),
        Some("2026-06-11T01:19:03Z"),
        "activeDeadlineSeconds runs from status.startTime, so a session that \
             waited two minutes to be scheduled does not lose two minutes"
    );
}

/// The caps the SPA pre-checks against are the ones the server will enforce
/// — carried through verbatim, never re-derived from a default. Publishing a
/// default here while the server refused at a configured value would have
/// the file table enable a file the download then rejects, into a problem
/// document a top-level navigation renders as raw JSON.
#[test]
fn a_session_publishes_the_deployments_own_download_caps() {
    let info = session_info(
        &job("j", "media", Some("2026-06-11T01:02:03Z"), Some(1020)),
        true,
        test_limits(),
    );
    assert_eq!(info.download_max_bytes, 7_000);
    assert_eq!(info.manifest_max_bytes, 900);
    assert_ne!(
        info.download_max_bytes,
        crate::config::DEFAULT_MAX_DOWNLOAD_BYTES as i64,
        "the fixture must differ from the default, or this proves nothing"
    );
}

#[tokio::test]
async fn a_read_that_accidentally_started_a_session_undoes_it_and_refuses() {
    // The GET-never-creates guarantee, at the exact interleaving that used
    // to break it: the pre-check saw a session, the attach landed on a
    // DIFFERENT Job (the old one expired between the two calls), so the
    // attach created one. Driven through the pool so the single-flight lock
    // and the starts permit are on the path too.
    let pool = SessionPool::new(limits(4, 4, 64));
    let deleted: Arc<std::sync::Mutex<Vec<String>>> = Arc::default();

    let recorder = deleted.clone();
    let result: Result<(&str, bool), ApiError> = pool
        .ensure(
            &key("media", "nas"),
            || async {
                reuse_or_undo(
                    "session",
                    false, // the UIDs differed: this attach created the Job
                    "kopiur-browse-nas-0badc0de",
                    problem(409, "session-required", "no session", "", "start one"),
                    |name| async move {
                        recorder.lock().expect("test lock").push(name);
                    },
                )
                .await
                .map(Some)
            },
            || async { unreachable!("the existing branch already refused") },
        )
        .await;

    let error = result.expect_err("a read must not create a session");
    assert_eq!(error.status(), 409);
    assert_eq!(error.0.r#type, "urn:kopiur:problem:session-required");
    assert_eq!(
        deleted.lock().expect("test lock").as_slice(),
        ["kopiur-browse-nas-0badc0de"],
        "the Job the attach created must be deleted, not left running"
    );
}

#[tokio::test]
async fn a_read_that_attached_to_the_session_it_found_is_served() {
    let undone: Arc<std::sync::Mutex<Vec<String>>> = Arc::default();
    let recorder = undone.clone();
    let served = reuse_or_undo(
        "session",
        true, // the UIDs matched: this is the session the pre-check saw
        "kopiur-browse-nas-0badc0de",
        problem(409, "session-required", "no session", "", "start one"),
        |name| async move {
            recorder.lock().expect("test lock").push(name);
        },
    )
    .await
    .expect("a reused session is served");

    assert_eq!(served, "session");
    assert!(
        undone.lock().expect("test lock").is_empty(),
        "nothing was created, so nothing may be deleted"
    );
}
