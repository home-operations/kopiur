//! decision() failing closed, and SarCache single-flight, caching and cluster-wide fan-out.

use super::*;

// --- decision(): failing closed -----------------------------------------

/// Three-valued in, two-valued out — and only a clean allow is an allow.
#[test]
fn only_an_unqualified_allow_reads_as_allowed() {
    let allow = SubjectAccessReviewStatus {
        allowed: true,
        denied: None,
        evaluation_error: None,
        reason: None,
    };
    assert!(decision(Some(&allow)));

    let no_opinion = SubjectAccessReviewStatus {
        allowed: false,
        denied: Some(false),
        evaluation_error: None,
        reason: None,
    };
    assert!(!decision(Some(&no_opinion)), "no opinion is not an allow");

    let contradictory = SubjectAccessReviewStatus {
        allowed: true,
        denied: Some(true),
        evaluation_error: None,
        reason: None,
    };
    assert!(
        !decision(Some(&contradictory)),
        "an explicit deny wins over allow — fail closed",
    );

    let errored = SubjectAccessReviewStatus {
        allowed: false,
        denied: None,
        evaluation_error: Some("webhook unreachable".to_owned()),
        reason: None,
    };
    assert!(!decision(Some(&errored)));

    assert!(!decision(None), "a status-less review is not an allow");
}

// --- SarCache: single-flight, caching, fan-out ---------------------------

/// A [`SarCache`] over a counting reviewer, so tests can assert how many
/// reviews actually escaped the cache.
///
/// `answer` decides each verdict from the key; `delay` makes the review slow
/// enough that concurrent callers genuinely overlap, which is the only way
/// to observe single-flighting rather than accidental serialization.
fn counting_cache(
    answer: impl Fn(&SarKey) -> bool + Send + Sync + 'static,
    delay: Duration,
) -> (SarCache, Arc<AtomicU64>) {
    let calls = Arc::new(AtomicU64::new(0));
    let seen = Arc::clone(&calls);
    let reviewer: Reviewer = Arc::new(move |key: SarKey| {
        seen.fetch_add(1, Ordering::SeqCst);
        let allowed = answer(&key);
        Box::pin(async move {
            if !delay.is_zero() {
                tokio::time::sleep(delay).await;
            }
            Ok(allowed)
        }) as BoxFuture<'static, Result<bool, OpsError>>
    });

    let metrics = Arc::new(UiMetrics::new(Arc::new(
        kopiur_telemetry::MetricsProvider::new("kopiur-ui-test"),
    )));
    let cache = SarCache::with_reviewer(
        reviewer,
        Duration::from_secs(60),
        256,
        metrics,
        Arc::new(Instant::now),
    );
    (cache, calls)
}

/// The finding this guards: N concurrent askers of the SAME question must
/// produce ONE review, not N. Without single-flight, one cold page load that
/// fans out over namespaces across concurrent requests multiplies into N×M
/// reviews for N distinct questions.
#[tokio::test]
async fn concurrent_identical_questions_produce_one_review() {
    let (cache, calls) = counting_cache(|_| true, Duration::from_millis(50));
    let id = identity("ada", &["sre"]);

    let results = futures::future::join_all(
        (0..16).map(|_| cache.allowed(&id, "list", "snapshots", Some("prod"), None)),
    )
    .await;

    for r in &results {
        assert!(*r.as_ref().expect("no review may fail here"));
    }
    assert_eq!(
        calls.load(Ordering::SeqCst),
        1,
        "16 concurrent identical questions must cost exactly one SubjectAccessReview",
    );
}

/// Single-flight must key on the whole question: different subjects and
/// different scopes are genuinely different reviews and must NOT be merged.
/// Merging them would be an authorization leak, not an optimization.
#[tokio::test]
async fn different_questions_are_not_merged() {
    let (cache, calls) = counting_cache(|_| true, Duration::from_millis(20));
    let ada = identity("ada", &["sre"]);
    let bob = identity("bob", &["sre"]);

    let _ = tokio::join!(
        cache.allowed(&ada, "list", "snapshots", Some("prod"), None),
        cache.allowed(&bob, "list", "snapshots", Some("prod"), None),
        cache.allowed(&ada, "list", "snapshots", Some("dev"), None),
        cache.allowed(&ada, "get", "snapshots", Some("prod"), None),
    );

    assert_eq!(
        calls.load(Ordering::SeqCst),
        4,
        "a different user, namespace or verb is a different question",
    );
}

/// After the first answer the cache serves everyone, so a repeated question
/// costs nothing.
#[tokio::test]
async fn a_repeated_question_is_answered_from_the_cache() {
    let (cache, calls) = counting_cache(|_| true, Duration::ZERO);
    let id = identity("ada", &[]);

    for _ in 0..5 {
        assert!(
            cache
                .allowed(&id, "list", "snapshots", None, None)
                .await
                .expect("review must succeed")
        );
    }
    assert_eq!(calls.load(Ordering::SeqCst), 1);
}

/// The single-flight registry must not become the unbounded map the decision
/// cache was bounded to avoid: entries are dropped once nobody is queued.
#[tokio::test]
async fn the_in_flight_registry_does_not_leak() {
    let (cache, _calls) = counting_cache(|_| true, Duration::ZERO);
    let id = identity("ada", &[]);

    for i in 0..20 {
        let ns = format!("ns-{i}");
        let _ = cache
            .allowed(&id, "list", "snapshots", Some(&ns), None)
            .await;
    }

    let held = cache
        .in_flight
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .len();
    assert_eq!(
        held, 0,
        "no question is still in flight, so none may be held"
    );
}

/// A cluster-wide allow short-circuits: one review, no per-namespace fan-out
/// at all. This is the common admin/operator case and must stay cheap.
#[tokio::test]
async fn a_cluster_wide_allow_costs_exactly_one_review() {
    let (cache, calls) = counting_cache(|_| true, Duration::ZERO);
    let id = identity("admin", &["cluster-admins"]);
    let candidates: BTreeSet<String> = (0..50).map(|i| format!("ns-{i}")).collect();

    let vis = cache
        .visible_namespaces(&id, "snapshots", &candidates)
        .await
        .expect("review must succeed");

    assert_eq!(vis, Visibility::All);
    assert_eq!(
        calls.load(Ordering::SeqCst),
        1,
        "a cluster-wide allow must not fan out over 50 namespaces",
    );
}

/// When the cluster-wide question is denied, exactly the permitted
/// namespaces come back — and the fan-out asks one review per candidate,
/// bounded by `NAMESPACE_SAR_CONCURRENCY` rather than issued all at once.
#[tokio::test]
async fn a_denied_cluster_wide_list_falls_back_to_the_permitted_namespaces() {
    // Deny cluster-wide (namespace: None); allow only `prod` and `dev`.
    let (cache, calls) = counting_cache(
        |key| matches!(key.namespace.as_deref(), Some("prod" | "dev")),
        Duration::ZERO,
    );
    let id = identity("ada", &["sre"]);
    let candidates: BTreeSet<String> = ["prod", "dev", "staging", "sandbox"]
        .iter()
        .map(|s| (*s).to_owned())
        .collect();

    let vis = cache
        .visible_namespaces(&id, "snapshots", &candidates)
        .await
        .expect("review must succeed");

    assert_eq!(
        vis,
        Visibility::Namespaces(["prod".to_owned(), "dev".to_owned()].into()),
    );
    assert_eq!(
        calls.load(Ordering::SeqCst),
        5,
        "one cluster-wide review plus one per candidate namespace",
    );
}

/// A failed review must not be cached — neither as an allow nor as a deny.
/// Remembering it as a deny would lock a permitted user out for the whole
/// TTL because of one transient apiserver blip.
#[tokio::test]
async fn a_failed_review_is_not_cached() {
    let calls = Arc::new(AtomicU64::new(0));
    let seen = Arc::clone(&calls);
    let reviewer: Reviewer = Arc::new(move |_key: SarKey| {
        let n = seen.fetch_add(1, Ordering::SeqCst);
        Box::pin(async move {
            if n == 0 {
                Err(OpsError::Forbidden {
                    verb: "create",
                    resource: "subjectaccessreviews",
                    scope: String::new(),
                    source: Box::new(kube::Error::Api(Box::new(
                        kube::core::Status::failure("denied", "Forbidden").with_code(403),
                    ))),
                })
            } else {
                Ok(true)
            }
        }) as BoxFuture<'static, Result<bool, OpsError>>
    });
    let metrics = Arc::new(UiMetrics::new(Arc::new(
        kopiur_telemetry::MetricsProvider::new("kopiur-ui-test"),
    )));
    let cache = SarCache::with_reviewer(
        reviewer,
        Duration::from_secs(60),
        256,
        metrics,
        Arc::new(Instant::now),
    );
    let id = identity("ada", &[]);

    assert!(
        cache
            .allowed(&id, "list", "snapshots", None, None)
            .await
            .is_err(),
        "the first review fails and must surface as an error",
    );
    assert!(
        cache
            .allowed(&id, "list", "snapshots", None, None)
            .await
            .expect("the retry succeeds"),
        "a failed review must be re-asked, never remembered",
    );
    assert_eq!(calls.load(Ordering::SeqCst), 2);
}
