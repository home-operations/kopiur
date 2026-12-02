use super::*;

use kopiur_kopia::{KopiaError, KopiaErrorClass};

#[test]
fn kube_and_missing_are_transient() {
    assert_eq!(
        Error::MissingDependency("repo".into()).class(),
        ErrorClass::Transient
    );
}

#[test]
fn missing_ca_bundle_is_transient_and_publishes() {
    // A `tls.caBundleRef` ConfigMap absent at resolution time is GitOps
    // apply ordering, exactly like MissingDependency: retry on the fast
    // transient cadence (the CM may land any moment), and keep the Warning
    // Event flowing — the client is healthy, only the ConfigMap is missing.
    let err =
        Error::MissingCaBundle("tls.caBundleRef ConfigMap team-a/private-ca not found".into());
    assert_eq!(err.class(), ErrorClass::Transient);
    assert!(!err.event_publish_futile());
    assert!(err.to_string().contains("missing CA bundle"));
    assert!(err.to_string().contains("team-a/private-ca"));
}

#[test]
fn blocked_on_grant_is_structural_not_a_hot_loop() {
    // Regression: the privileged-mover namespace opt-in used to be
    // MissingDependency (Transient), so a blocked Snapshot re-checked —
    // and re-logged the refusal — every 30s, forever. The Namespace watch
    // now delivers the grant immediately; the requeue is a slow backstop.
    let err = Error::BlockedOnGrant("namespace `app` has not opted in".into());
    assert_eq!(err.class(), ErrorClass::Structural);
    assert!(err.to_string().contains("waiting for a grant"));
    assert!(err.to_string().contains("namespace `app` has not opted in"));
}

#[test]
fn missing_recorded_identity_is_structural_not_a_hot_loop() {
    // The `inheritSecurityContextFrom.snapshot` hold is permanent-shaped (it
    // clears when the catalog scan lands or the spec changes), so it must
    // requeue on the slow structural cadence (300s), never the fast transient
    // one — the reconciler already wrote the condition + Event.
    let err =
        Error::MissingRecordedIdentity("Snapshot `app/pg-b1` carries no recorded identity".into());
    assert_eq!(err.class(), ErrorClass::Structural);
    assert!(err.to_string().contains("missing recorded identity"));
    assert!(err.to_string().contains("app/pg-b1"));
    assert!(!err.event_publish_futile());
}

#[test]
fn missing_source_pvc_is_structural_not_a_hot_loop() {
    // Issue #382: a Snapshot whose DIRECT source PVC was deleted used to
    // surface as MissingDependency (Transient) and retry every 30-60s
    // forever. The absence is permanent-shaped — no PVC watch exists on the
    // Snapshot controller, and only a human recreating the PVC (or
    // repointing the policy's sources) clears it — so it holds on the slow
    // structural cadence (300s), precedent `MissingRecordedIdentity`. The
    // reconciler writes the `SourcePvcAvailable=False` gate + Warning Event
    // before returning this, so the hold is never silent.
    let err = Error::MissingSourcePvc("source PVC `app/data` does not exist".into());
    assert_eq!(err.class(), ErrorClass::Structural);
    assert!(!err.event_publish_futile());
    assert!(err.to_string().contains("missing source PVC"));
    assert!(err.to_string().contains("app/data"));
}

#[test]
fn missing_source_pvc_message_is_byte_stable() {
    // The condition/Event message must not carry timestamps or attempt
    // counters: volatile status bytes self-trigger the primary watch and
    // hot-loop the reconciler. Two renders of the same error must be
    // byte-identical.
    let make = || Error::MissingSourcePvc("source PVC `app/data` does not exist".into());
    assert_eq!(make().to_string(), make().to_string());
}

#[test]
fn inherit_source_missing_is_structural_not_a_hot_loop() {
    // Issue #464: a `workloadSelector` that matches no pod (the workload is
    // scaled to zero — precisely when a quiesced backup is most useful) used
    // to surface as a generic MissingDependency (Transient) and re-check
    // every 30s forever with no condition naming the selector. Nothing in
    // kopiur can scale the workload up, so it holds on the slow structural
    // cadence (300s), precedent `MissingRecordedIdentity`, behind the
    // `SecurityContextResolved=False` gate + Warning Event the reconciler
    // writes first.
    let err = Error::InheritSourceMissing(
        "mover.inheritSecurityContextFrom (workloadSelector `app=pg`) resolved no \
             securityContext"
            .into(),
    );
    assert_eq!(err.class(), ErrorClass::Structural);
    assert!(!err.event_publish_futile());
    assert!(
        err.to_string()
            .contains("mover securityContext could not be resolved")
    );
    assert!(err.to_string().contains("app=pg"));
}

#[test]
fn inherit_source_missing_message_is_byte_stable() {
    // The condition/Event message rides a 300s requeue, so a volatile byte
    // (timestamp, attempt counter) would re-write status every pass, bump
    // resourceVersion, wake the primary watch and hot-loop the reconciler.
    let make = || Error::InheritSourceMissing("workloadSelector `app=pg` matched no pod".into());
    assert_eq!(make().to_string(), make().to_string());
}

#[test]
fn webhook_setup_is_transient() {
    // Webhook-TLS setup retries (the config/namespace may not exist yet at
    // boot); it must never hard-stop the controller.
    assert_eq!(
        Error::WebhookSetup("no such config".into()).class(),
        ErrorClass::Transient
    );
}

#[test]
fn webhook_cert_is_transient_and_keeps_the_source_chain() {
    // The typed cert-minting failure classifies exactly like WebhookSetup
    // (retry, degrade-not-crash) but preserves the rcgen source error.
    let err = Error::WebhookCert(crate::webhook_tls::CertError::Generate(
        rcgen::Error::CouldNotParseCertificate,
    ));
    assert_eq!(err.class(), ErrorClass::Transient);
    assert!(err.to_string().contains("could not create the CA"));
    assert!(
        std::error::Error::source(&err).is_some(),
        "the CertError source chain must stay inspectable"
    );
}

#[test]
fn kopia_class_follows_retryability() {
    // A retryable kopia class (backend unreachable / locked) is Transient —
    // worth a 30 s retry.
    let retryable = KopiaError::NonZeroExit {
        args: "repository connect".into(),
        code: Some(1),
        class: KopiaErrorClass::RepositoryUnavailable,
        stderr_tail: "dial tcp: connection refused".into(),
    };
    assert_eq!(Error::Kopia(retryable).class(), ErrorClass::Transient);

    // A non-retryable kopia class (filesystem permission denied — the reported
    // bug) is Terminal: hard-stop, do NOT requeue on a tight loop.
    let terminal = KopiaError::NonZeroExit {
        args: "repository connect".into(),
        code: Some(1),
        class: KopiaErrorClass::PermissionDenied,
        stderr_tail: "open /repo/.shards.tmp.deadbeef: permission denied".into(),
    };
    assert_eq!(Error::Kopia(terminal).class(), ErrorClass::Terminal);

    // EmptyOutput maps to Unknown, which is non-retryable → Terminal.
    let unknown = KopiaError::EmptyOutput {
        context: "x".into(),
        stderr_tail: String::new(),
    };
    assert_eq!(Error::Kopia(unknown).class(), ErrorClass::Terminal);
}

#[test]
fn validation_and_schedule_are_structural() {
    assert_eq!(
        Error::Validation("bad".into()).class(),
        ErrorClass::Structural
    );
    assert_eq!(
        Error::InvalidSchedule("nope".into()).class(),
        ErrorClass::Structural
    );
    assert_eq!(
        Error::Invariant("no name".into()).class(),
        ErrorClass::Structural
    );
}

// NOTE: a typo'd KOPIUR_HTTP_ADDR is no longer an `Error` variant — the
// address is validated by the clap value parser at startup, before any
// reconciler exists. Its actionable-message contract is asserted in
// `crate::config::tests::http_addr_invalid_value_fails_loudly_with_an_actionable_message`.

#[test]
fn action_cadence_per_class() {
    assert_eq!(
        ErrorClass::Transient.action(),
        Action::requeue(Duration::from_secs(30))
    );
    assert_eq!(
        ErrorClass::Structural.action(),
        Action::requeue(Duration::from_secs(300))
    );
    // The whole point of the fix: a terminal error does NOT requeue at the
    // transient 30 s cadence — it goes quiet on the 30 min heartbeat.
    let terminal = ErrorClass::Terminal.action();
    assert_eq!(terminal, Action::requeue(Duration::from_secs(1800)));
    assert_ne!(terminal, Action::requeue(Duration::from_secs(30)));
}

// --- transient requeue jitter (apiserver-outage incident): a flat 30s
// requeue re-synchronized every failed object into one retry wave. The
// jitter is DETERMINISTIC (FNV — the croner-H convention: no RNG, stable
// across restarts) and spread per OBJECT across [30s, 60s), so a given
// object's cadence stays debuggable while the fleet de-synchronizes.
// Scope honesty: watch-driven re-triggers (recovery re-lists) override any
// requeue — the scheduler keeps the EARLIER deadline — so this shapes
// steady-state REPEAT failures; the recovery stampede is bounded by the
// reconcile-concurrency cap, not by jitter. ---

#[test]
fn transient_requeue_is_jittered_within_one_to_two_backoffs() {
    for (kind, ns, name) in [
        ("Snapshot", Some("media"), "qbittorrent-b2-20260721"),
        ("SnapshotSchedule", Some("default"), "paperless-b2"),
        ("SnapshotPolicy", Some("media"), "bazarr-b2"),
        ("ClusterRepository", None, "nas"),
    ] {
        let d = jittered_transient_requeue(kind, ns, name);
        assert!(
            d >= TRANSIENT_BACKOFF && d < TRANSIENT_BACKOFF * 2,
            "{kind}/{ns:?}/{name}: {d:?} must land in [30s, 60s)"
        );
    }
}

#[test]
fn transient_jitter_is_deterministic_per_object() {
    // HA-replica/restart stability, same as croner-H: identical inputs →
    // identical requeue, every time.
    let a = jittered_transient_requeue("Snapshot", Some("media"), "seerr");
    let b = jittered_transient_requeue("Snapshot", Some("media"), "seerr");
    assert_eq!(a, b);
}

#[test]
fn transient_jitter_spreads_across_objects() {
    let distinct: std::collections::BTreeSet<Duration> = (0..100)
        .map(|i| jittered_transient_requeue("Snapshot", Some("media"), &format!("app-{i}")))
        .collect();
    assert!(
        distinct.len() > 10,
        "100 objects must spread across well over 10 of the 30 one-second \
             buckets, got {}",
        distinct.len()
    );
}

// --- regression (apiserver-outage EMFILE fix): `error_policy_for` used to
// fire-and-forget a Warning-Event POST for EVERY failed reconcile — even
// when the failure itself was the kube client's transport being down, so
// each failure spawned another socket-opening request against the dead
// apiserver. Transport-level failures must suppress the (futile) publish;
// API-level answers (403/429/503 from a live apiserver) must keep it. ---

#[test]
fn transport_level_kube_errors_suppress_the_failure_event() {
    // The incident signature: `ServiceError: client error (Connect)`.
    let connect = Error::Kube(kube::Error::Service("client error (Connect)".into()));
    assert!(connect.event_publish_futile());
    // A connection that died mid-stream is the same broken transport.
    let read = Error::Kube(kube::Error::ReadEvents(std::io::Error::other(
        "connection reset by peer",
    )));
    assert!(read.event_publish_futile());
}

#[test]
fn api_level_kube_errors_still_publish() {
    // The apiserver ANSWERED — an Event publish is possible and valuable
    // (during a half-alive apiserver these are exactly the breadcrumbs a
    // user greps for). 403: RBAC gap; 503: overloaded but alive.
    for code in [403u16, 429, 503] {
        let err = Error::Kube(kube::Error::Api(Box::new(kube::core::Status {
            code,
            ..Default::default()
        })));
        assert!(
            !err.event_publish_futile(),
            "Api({code}) must keep publishing"
        );
    }
}

#[test]
fn non_kube_errors_always_publish() {
    // Everything that is not a kube transport failure reached the error
    // policy over a WORKING client — the Event is the user-visible surface.
    for err in [
        Error::MissingDependency("repo `x` not found".into()),
        Error::Validation("bad spec".into()),
        Error::BlockedOnGrant("namespace not opted in".into()),
        Error::InvalidSchedule("bad cron".into()),
        Error::Invariant("no name".into()),
        Error::WebhookSetup("no config".into()),
    ] {
        assert!(!err.event_publish_futile(), "{err} must keep publishing");
    }
    let kopia = Error::Kopia(KopiaError::NonZeroExit {
        args: "repository connect".into(),
        code: Some(1),
        class: KopiaErrorClass::RepositoryUnavailable,
        stderr_tail: "dial tcp: connection refused".into(),
    });
    assert!(!kopia.event_publish_futile());
}

// -- the policy itself, against a request-recording mock client --

use std::sync::{Arc, Mutex};

use http::{Request, Response, StatusCode};
use kube::Client;
use kube::client::Body;

/// Recorded API call: HTTP method + path.
type Recorded = (String, String);

/// A kube `Client` that records every request and answers POSTs by echoing
/// the posted body back (a created Event parses as itself), everything
/// else with 200 `{}`.
fn recording_client(log: Arc<Mutex<Vec<Recorded>>>) -> Client {
    let svc = tower::service_fn(move |req: Request<Body>| {
        let log = log.clone();
        async move {
            let method = req.method().as_str().to_string();
            let path = req.uri().path().to_string();
            let bytes = http_body_util::BodyExt::collect(req.into_body())
                .await
                .expect("collect request body")
                .to_bytes();
            log.lock().unwrap().push((method.clone(), path));
            let (status, body) = if method == "POST" {
                (StatusCode::CREATED, bytes.to_vec())
            } else {
                (StatusCode::OK, b"{}".to_vec())
            };
            let resp = Response::builder()
                .status(status)
                .header("content-type", "application/json")
                .body(Body::from(body))
                .unwrap();
            Ok::<_, std::convert::Infallible>(resp)
        }
    });
    Client::new(svc, "test-ns")
}

fn test_obj(name: &str) -> k8s_openapi::api::core::v1::ConfigMap {
    k8s_openapi::api::core::v1::ConfigMap {
        metadata: kube::core::ObjectMeta {
            name: Some(name.to_string()),
            namespace: Some("test-ns".to_string()),
            uid: Some("00000000-0000-0000-0000-000000000000".to_string()),
            ..Default::default()
        },
        ..Default::default()
    }
}

/// Let the (current-thread) runtime drive any spawned publish to
/// completion; deterministic — if nothing was spawned, nothing can run.
async fn drain_spawned(log: &Arc<Mutex<Vec<Recorded>>>) {
    for _ in 0..64 {
        if !log.lock().unwrap().is_empty() {
            break;
        }
        tokio::task::yield_now().await;
    }
}

#[tokio::test]
async fn error_policy_skips_event_post_for_transport_errors() {
    let log = Arc::new(Mutex::new(Vec::new()));
    let ctx = crate::context::Context::test_context(recording_client(log.clone()));
    let err = Error::Kube(kube::Error::Service("client error (Connect)".into()));
    let _ = error_policy_for("Snapshot", &test_obj("storm-a"), &err, &ctx);
    drain_spawned(&log).await;
    assert!(
        log.lock().unwrap().is_empty(),
        "a transport-level failure must not spawn an Event POST over the same dead transport"
    );
}

#[tokio::test]
async fn error_policy_publishes_event_post_for_api_errors() {
    let log = Arc::new(Mutex::new(Vec::new()));
    let ctx = crate::context::Context::test_context(recording_client(log.clone()));
    let err = Error::Kube(kube::Error::Api(Box::new(kube::core::Status {
        code: 503,
        ..Default::default()
    })));
    let _ = error_policy_for("Snapshot", &test_obj("alive-a"), &err, &ctx);
    drain_spawned(&log).await;
    let log = log.lock().unwrap();
    assert_eq!(
        log.len(),
        1,
        "an API-level failure must publish exactly one Warning Event; got {log:?}"
    );
    assert_eq!(log[0].0, "POST");
    assert!(log[0].1.contains("/events"), "{}", log[0].1);
}

#[tokio::test]
async fn error_policy_transient_action_differs_across_objects() {
    // THE wave-breaking regression test: two different objects failing
    // transiently at the same instant must NOT be requeued for the same
    // instant again. (Before the fix both got a flat 30s.)
    let ctx =
        crate::context::Context::test_context(recording_client(Arc::new(Mutex::new(Vec::new()))));
    // A transport error, which also skips the Event publish — the Action
    // is the entire observable output here.
    let err = Error::Kube(kube::Error::Service("client error (Connect)".into()));
    let a = error_policy_for("Snapshot", &test_obj("qbittorrent-b2"), &err, &ctx);
    let b = error_policy_for("Snapshot", &test_obj("photos-b2"), &err, &ctx);
    assert_ne!(
        a, b,
        "two objects' transient requeues must land in different jitter buckets"
    );
}

#[tokio::test]
async fn error_policy_structural_and_terminal_cadence_unchanged() {
    // Jitter is a Transient-only concern: structural failures need a human
    // spec fix (they don't correlate into waves) and terminal wakes are
    // no-op heartbeats behind the terminal gate.
    let ctx =
        crate::context::Context::test_context(recording_client(Arc::new(Mutex::new(Vec::new()))));
    let structural = error_policy_for(
        "SnapshotPolicy",
        &test_obj("bad-spec"),
        &Error::Validation("bad".into()),
        &ctx,
    );
    assert_eq!(structural, Action::requeue(STRUCTURAL_BACKOFF));
    let terminal = error_policy_for(
        "SnapshotPolicy",
        &test_obj("perm-denied"),
        &Error::Kopia(KopiaError::NonZeroExit {
            args: "repository connect".into(),
            code: Some(1),
            class: KopiaErrorClass::PermissionDenied,
            stderr_tail: "permission denied".into(),
        }),
        &ctx,
    );
    assert_eq!(terminal, Action::requeue(TERMINAL_HEARTBEAT));
}
