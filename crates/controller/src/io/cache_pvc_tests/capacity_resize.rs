use super::*;

async fn ensure(
    current: &'static str,
    requested: &str,
    sc: Sc,
    patch_refused: bool,
) -> (EnsuredCachePvc, Vec<String>) {
    let log = Arc::new(Mutex::new(Vec::new()));
    let client = apiserver(current, sc, patch_refused, log.clone());
    let out = ensure_cache_pvc(
        &client,
        "ns",
        "kopiur-cache-pg",
        &in_namespace(),
        requested,
        Some("fast"),
    )
    .await
    .expect("ensure_cache_pvc");
    let log = log.lock().unwrap().clone();
    (ensured(out), log)
}

#[tokio::test]
async fn a_larger_capacity_grows_the_claim_when_the_class_allows_expansion() {
    let (out, log) = ensure("1Gi", "2Gi", Sc::Allows, false).await;
    assert_eq!(
        out.resize,
        CachePvcResize::Expanded {
            from: "1Gi".into(),
            to: "2Gi".into()
        }
    );
    let p = patches(&log);
    assert_eq!(p.len(), 1, "exactly one PATCH: {log:?}");
    assert!(
        p[0].contains(r#""storage":"2Gi""#),
        "the PATCH must set spec.resources.requests.storage: {}",
        p[0]
    );
    // Budgets fit what is BOUND now (the resize is still pending), not the new
    // request — a pending resize can never let kopia outgrow the volume.
    assert_eq!(out.capacity, "1Gi");
}

#[tokio::test]
async fn a_class_without_expansion_is_refused_without_patching() {
    let (out, log) = ensure("1Gi", "2Gi", Sc::Forbids, false).await;
    match &out.resize {
        CachePvcResize::ExpansionNotAllowed {
            current,
            requested,
            reason,
        } => {
            assert_eq!((current.as_str(), requested.as_str()), ("1Gi", "2Gi"));
            assert!(reason.contains("allowVolumeExpansion"), "{reason}");
        }
        other => panic!("expected ExpansionNotAllowed, got {other:?}"),
    }
    assert!(patches(&log).is_empty(), "must not PATCH: {log:?}");
    assert_eq!(out.capacity, "1Gi");
}

#[tokio::test]
async fn a_missing_class_is_refused_without_patching() {
    let (out, log) = ensure("1Gi", "2Gi", Sc::Missing, false).await;
    assert!(
        matches!(&out.resize, CachePvcResize::ExpansionNotAllowed { reason, .. } if reason.contains("no longer exists")),
        "{:?}",
        out.resize
    );
    assert!(patches(&log).is_empty());
}

#[tokio::test]
async fn an_unreadable_class_lets_the_apiserver_decide() {
    // A namespace-scoped install cannot GET StorageClasses: try the patch.
    let (out, log) = ensure("1Gi", "2Gi", Sc::Unreadable, false).await;
    assert!(
        matches!(out.resize, CachePvcResize::Expanded { .. }),
        "{:?}",
        out.resize
    );
    assert_eq!(patches(&log).len(), 1);
    // ...and the apiserver refusing that patch is surfaced, not a reconcile error.
    let (out, _) = ensure("1Gi", "2Gi", Sc::Unreadable, true).await;
    assert!(
        matches!(&out.resize, CachePvcResize::ExpansionNotAllowed { reason, .. } if reason.contains("refused")),
        "{:?}",
        out.resize
    );
}

#[tokio::test]
async fn a_smaller_capacity_never_shrinks_the_claim() {
    let (out, log) = ensure("4Gi", "2Gi", Sc::Allows, false).await;
    assert_eq!(
        out.resize,
        CachePvcResize::ShrinkRefused {
            current: "4Gi".into(),
            requested: "2Gi".into()
        }
    );
    assert!(
        patches(&log).is_empty(),
        "a shrink must never PATCH: {log:?}"
    );
    // Budgets follow the smaller requested capacity.
    assert_eq!(out.capacity, "2Gi");
}

#[tokio::test]
async fn an_unchanged_capacity_touches_nothing() {
    // `2048Mi` == `2Gi`: compared as quantities, not strings.
    let (out, log) = ensure("2Gi", "2048Mi", Sc::Allows, false).await;
    assert_eq!(out.resize, CachePvcResize::Unchanged);
    assert!(patches(&log).is_empty());
    assert!(
        !log.iter().any(|l| l.contains("storageclasses")),
        "no StorageClass read without a resize: {log:?}"
    );
}

#[test]
fn resize_direction_compares_quantities() {
    assert_eq!(resize_direction("1Gi", "2Gi"), ResizeDirection::Grow);
    assert_eq!(resize_direction("2Gi", "1Gi"), ResizeDirection::Shrink);
    assert_eq!(resize_direction("1Gi", "1024Mi"), ResizeDirection::Same);
    assert_eq!(resize_direction("1G", "1Gi"), ResizeDirection::Grow);
    // Never resize on a guess.
    assert_eq!(resize_direction("garbage", "2Gi"), ResizeDirection::Same);
}

#[test]
fn effective_capacity_is_the_smallest_known_size() {
    let pvc: PersistentVolumeClaim = serde_json::from_value(pvc_json("4Gi", Some("3Gi"))).unwrap();
    assert_eq!(effective_cache_capacity("8Gi", &pvc), "3Gi");
    assert_eq!(effective_cache_capacity("2Gi", &pvc), "2Gi");
    let unbound: PersistentVolumeClaim = serde_json::from_value(pvc_json("4Gi", None)).unwrap();
    assert_eq!(effective_cache_capacity("8Gi", &unbound), "4Gi");
}

#[test]
fn storage_class_expansion_needs_an_explicit_true() {
    let sc = |allow: Option<bool>| k8s_openapi::api::storage::v1::StorageClass {
        allow_volume_expansion: allow,
        ..Default::default()
    };
    assert!(storage_class_allows_expansion(&sc(Some(true))));
    assert!(!storage_class_allows_expansion(&sc(Some(false))));
    assert!(!storage_class_allows_expansion(&sc(None)));
}

/// Greptile on #707: when a sibling run wins the create race (409), the claim
/// that now exists may be SMALLER than this run's requested capacity (the policy's
/// capacity changed between the two runs). Reporting the requested capacity sized
/// this run's budgets against a disk it does not have; the winner is re-read and
/// its effective capacity is used instead.
#[tokio::test]
async fn a_lost_create_race_reports_the_winning_claims_capacity() {
    let gets = Arc::new(Mutex::new(0u32));
    let log = Arc::new(Mutex::new(Vec::new()));
    let svc = {
        let (gets, log) = (gets.clone(), log.clone());
        tower::service_fn(move |req: Request<Body>| {
            let (gets, log) = (gets.clone(), log.clone());
            async move {
                let method = req.method().as_str().to_string();
                log.lock().unwrap().push(method.clone());
                let (status, json) = match method.as_str() {
                    // First GET: absent (so this run tries to create). Later GETs:
                    // the sibling's winning claim, 64Mi.
                    "GET" => {
                        let mut n = gets.lock().unwrap();
                        *n += 1;
                        if *n == 1 {
                            (StatusCode::NOT_FOUND, status_body(404))
                        } else {
                            (StatusCode::OK, pvc_json("64Mi", Some("64Mi")))
                        }
                    }
                    "POST" => (
                        StatusCode::CONFLICT,
                        serde_json::json!({
                            "kind": "Status", "apiVersion": "v1", "status": "Failure",
                            "message": "already exists", "reason": "AlreadyExists", "code": 409,
                        }),
                    ),
                    _ => (StatusCode::NOT_FOUND, status_body(404)),
                };
                Ok::<_, std::convert::Infallible>(
                    Response::builder()
                        .status(status)
                        .header("content-type", "application/json")
                        .body(Body::from(serde_json::to_vec(&json).unwrap()))
                        .unwrap(),
                )
            }
        })
    };
    let client = Client::new(svc, "ns");
    let out = ensured(
        ensure_cache_pvc(
            &client,
            "ns",
            "kopiur-cache-pg",
            &in_namespace(),
            "128Mi",
            Some("fast"),
        )
        .await
        .expect("a lost create race is not an error"),
    );
    assert_eq!(
        out.capacity, "64Mi",
        "budgets must fit the winning claim, not this run's request"
    );
    assert_eq!(out.claim_name, "kopiur-cache-pg");
    assert!(
        log.lock().unwrap().iter().filter(|m| *m == "GET").count() >= 2,
        "the winner must be re-read"
    );
}
