use super::*;

/// The claim is in the operator namespace and its policy is not, so it must
/// carry the policy's UID label and NO owner reference: the garbage collector
/// deletes a dependent whose owner it cannot find in the dependent's namespace.
#[tokio::test]
async fn a_central_policys_claim_is_created_with_its_uid_label_and_no_owner_reference() {
    let (out, log) =
        ensure_central(None, StatusCode::CREATED, &central_policy("uid-pg"), "5Gi").await;
    assert_eq!(ensured(out).capacity, "5Gi");
    let posts: Vec<&String> = log.iter().filter(|l| l.starts_with("POST")).collect();
    assert_eq!(posts.len(), 1, "exactly one create: {log:?}");
    assert!(
        posts[0].starts_with("POST /api/v1/namespaces/kopiur-system/persistentvolumeclaims "),
        "the claim is created in the mover's namespace: {}",
        posts[0]
    );
    let body = posts[0].splitn(3, ' ').nth(2).expect("POST body");
    let created: PersistentVolumeClaim = serde_json::from_str(body).expect("posted claim");
    assert_eq!(created.metadata.owner_references, None);
    assert_eq!(
        created
            .metadata
            .labels
            .as_ref()
            .and_then(|l| l.get(CENTRAL_POLICY_UID_LABEL))
            .map(String::as_str),
        Some("uid-pg")
    );
}

/// The second run of a policy finds the claim of the first, and grows it.
#[tokio::test]
async fn a_central_policy_reuses_and_grows_its_own_claim() {
    let (out, log) = ensure_central(
        Some(central_claim_json("1Gi", "uid-pg")),
        StatusCode::CREATED,
        &central_policy("uid-pg"),
        "1Gi",
    )
    .await;
    assert_eq!(ensured(out).resize, CachePvcResize::Unchanged);
    assert!(writes(&log).is_empty(), "a reuse writes nothing: {log:?}");

    let (out, log) = ensure_central(
        Some(central_claim_json("1Gi", "uid-pg")),
        StatusCode::CREATED,
        &central_policy("uid-pg"),
        "2Gi",
    )
    .await;
    assert!(
        matches!(ensured(out).resize, CachePvcResize::Expanded { .. }),
        "{log:?}"
    );
    assert_eq!(patches(&log).len(), 1);
}

/// Policies of every namespace, and in-namespace owners of the operator
/// namespace, share one namespace. A claim that does not carry this policy's UID
/// holds someone else's kopia cache: it is never mounted, resized, or adopted.
#[tokio::test]
async fn a_central_policy_never_touches_a_claim_that_is_not_its_own() {
    for (what, stored) in [
        (
            "another policy's central claim",
            central_claim_json("1Gi", "uid-other"),
        ),
        (
            "an in-namespace owner's claim",
            pvc_json("1Gi", Some("1Gi")),
        ),
    ] {
        // A larger capacity: a claim taken for its own would be PATCHed.
        let (out, log) = ensure_central(
            Some(stored),
            StatusCode::CREATED,
            &central_policy("uid-pg"),
            "2Gi",
        )
        .await;
        assert_eq!(out, CachePvcClaim::Foreign, "{what}");
        assert!(
            writes(&log).is_empty(),
            "{what} must not be written: {log:?}"
        );
    }
}

/// The other direction: an in-namespace owner of the operator namespace whose
/// claim name equals a central claim's must not mount or resize that claim.
#[tokio::test]
async fn an_in_namespace_owner_never_touches_a_central_claim() {
    let (out, log) = ensure_central(
        Some(central_claim_json("1Gi", "uid-pg")),
        StatusCode::CREATED,
        &in_namespace(),
        "2Gi",
    )
    .await;
    assert_eq!(out, CachePvcClaim::Foreign);
    assert!(writes(&log).is_empty(), "{log:?}");
}

/// A create that loses to a claim of someone else is foreign too, not "reuse
/// the winner".
#[tokio::test]
async fn a_lost_create_race_against_a_foreign_claim_is_foreign() {
    let gets = Arc::new(Mutex::new(0u32));
    let svc = {
        let gets = gets.clone();
        tower::service_fn(move |req: Request<Body>| {
            let gets = gets.clone();
            async move {
                let (status, json) = match req.method().as_str() {
                    "GET" => {
                        let mut n = gets.lock().unwrap();
                        *n += 1;
                        if *n == 1 {
                            (StatusCode::NOT_FOUND, status_body(404))
                        } else {
                            (StatusCode::OK, central_claim_json("1Gi", "uid-other"))
                        }
                    }
                    "POST" => (StatusCode::CONFLICT, status_body(409)),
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
    let client = Client::new(svc, "kopiur-system");
    let out = ensure_cache_pvc(
        &client,
        "kopiur-system",
        "kopiur-cache-pg",
        &central_policy("uid-pg"),
        "1Gi",
        Some("fast"),
    )
    .await
    .expect("a lost create race is not an error");
    assert_eq!(out, CachePvcClaim::Foreign);
}
