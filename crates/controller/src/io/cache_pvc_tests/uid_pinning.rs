use super::*;

// --- #760 review: a resize can only change the claim that was read ----------

/// The ownership check and the resize are two requests. The PATCH carries the
/// UID of the claim that was checked, so the API server refuses it for a claim
/// that replaced that one under the same name in between.
#[tokio::test]
async fn the_resize_patch_is_pinned_to_the_uid_of_the_claim_that_was_read() {
    let (_, log) = ensure_central(
        Some(central_claim_json("1Gi", "uid-pg")),
        StatusCode::CREATED,
        &central_policy("uid-pg"),
        "2Gi",
    )
    .await;
    let p = patches(&log);
    assert_eq!(p.len(), 1, "{log:?}");
    assert!(
        p[0].contains(r#""metadata":{"uid":"pvc-stored"}"#),
        "the PATCH must carry the UID of the claim it read: {}",
        p[0]
    );
}

/// The answer of a real kube-apiserver (v1.35) to a merge patch whose
/// `metadata.uid` is not the stored object's.
fn uid_mismatch_status() -> serde_json::Value {
    serde_json::json!({
        "kind": "Status", "apiVersion": "v1", "metadata": {}, "status": "Failure",
        "message": "PersistentVolumeClaim \"kopiur-cache-pg\" is invalid: metadata.uid: \
                    Invalid value: \"pvc-stored\": field is immutable",
        "reason": "Invalid",
        "details": {
            "name": "kopiur-cache-pg", "kind": "PersistentVolumeClaim",
            "causes": [{
                "reason": "FieldValueInvalid",
                "message": "Invalid value: \"pvc-stored\": field is immutable",
                "field": "metadata.uid",
            }],
        },
        "code": 422,
    })
}

#[test]
fn a_uid_mismatch_is_told_apart_from_a_refused_expansion() {
    use crate::io::refused_for_uid;
    let status =
        |v: serde_json::Value| -> kube::core::Status { serde_json::from_value(v).expect("Status") };
    assert!(refused_for_uid(&status(uid_mismatch_status())));
    // The apiserver's own expansion refusals (403 and 422) name other fields.
    assert!(!refused_for_uid(&status(status_body(403))));
    let mut expansion = uid_mismatch_status();
    expansion["details"]["causes"][0]["field"] = "spec.resources.requests.storage".into();
    assert!(!refused_for_uid(&status(expansion)));
}

/// A replaced claim is not "this StorageClass cannot expand": that outcome
/// would mount the replacement by name. The pass fails, and the next one
/// decides from the claim that is there then.
#[tokio::test]
async fn a_claim_replaced_before_the_resize_fails_the_pass_instead_of_being_mounted() {
    let svc = tower::service_fn(move |req: Request<Body>| async move {
        let path = req.uri().path().to_string();
        let (status, json) = match req.method().as_str() {
            "GET" if path.contains("/persistentvolumeclaims/") => {
                (StatusCode::OK, central_claim_json("1Gi", "uid-pg"))
            }
            "GET" if path.ends_with("/storageclasses/fast") => {
                (StatusCode::OK, storage_class(true))
            }
            "PATCH" => (StatusCode::UNPROCESSABLE_ENTITY, uid_mismatch_status()),
            _ => (StatusCode::NOT_FOUND, status_body(404)),
        };
        Ok::<_, std::convert::Infallible>(
            Response::builder()
                .status(status)
                .header("content-type", "application/json")
                .body(Body::from(serde_json::to_vec(&json).unwrap()))
                .unwrap(),
        )
    });
    let err = ensure_cache_pvc(
        &Client::new(svc, "kopiur-system"),
        "kopiur-system",
        "kopiur-cache-pg",
        &central_policy("uid-pg"),
        "2Gi",
        Some("fast"),
    )
    .await
    .expect_err("a replaced claim must not be reported as a refused expansion");
    assert!(matches!(err, crate::error::Error::Kube(_)), "{err:?}");
}

/// A create that conflicts with a claim that is gone again by the re-read has
/// no claim to mount. Reporting success left the mover pod waiting on a PVC
/// that does not exist.
#[tokio::test]
async fn a_create_conflict_with_a_vanished_claim_is_retried_not_mounted() {
    let log = Arc::new(Mutex::new(Vec::new()));
    let client = claim_apiserver(None, Some(live_policy()), StatusCode::CONFLICT, log.clone());
    let err = ensure_cache_pvc(
        &client,
        "kopiur-system",
        "kopiur-cache-pg",
        &central_policy("uid-pg"),
        "1Gi",
        Some("fast"),
    )
    .await
    .expect_err("there is no claim to mount");
    assert_eq!(
        err.class(),
        crate::error::ErrorClass::Transient,
        "a transient error, so the next pass creates the claim: {err:?}"
    );
}
