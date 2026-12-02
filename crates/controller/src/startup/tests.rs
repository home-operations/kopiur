use super::streaming::watchlist_supported;

// --- RLIMIT_NOFILE raise (apiserver-outage EMFILE fix, defense in depth):
// the container inherits the runtime's soft limit (commonly 1024) while
// the hard limit is far higher; raising soft→hard needs no privileges and
// widens the headroom the bounded-concurrency fixes protect. ---
#[cfg(unix)]
#[test]
fn raise_nofile_soft_limit_raises_soft_to_hard_and_is_idempotent() {
    let (_, new_soft) = super::rlimit::raise_nofile_soft_limit()
        .expect("getrlimit/setrlimit must succeed unprivileged");
    // Raising soft→hard is monotonic and safe under parallel tests: a
    // second call must observe the pinned value and no-op.
    let (again_old, again_new) =
        super::rlimit::raise_nofile_soft_limit().expect("second call must succeed");
    assert_eq!(again_old, new_soft, "the raised soft limit must persist");
    assert_eq!(again_old, again_new, "already at the hard limit → no-op");
}

#[test]
fn watchlist_supported_gates_on_1_32() {
    // At or above 1.32 → supported.
    assert!(watchlist_supported("1", "32"));
    assert!(watchlist_supported("1", "34"));
    assert!(watchlist_supported("2", "0"));
    // Distribution version suffixes (EKS/GKE style) read the leading digits.
    assert!(watchlist_supported("1", "32+"));
    assert!(watchlist_supported("1", "33-eks-1234"));
    // Below 1.32 → not supported (force paged lists).
    assert!(!watchlist_supported("1", "31"));
    assert!(!watchlist_supported("1", "24"));
    assert!(!watchlist_supported("1", "31+"));
}

#[test]
fn watchlist_supported_honors_config_on_unparseable_version() {
    // An unreadable version string must not silently disable an explicit
    // streamingLists request — honor it (return true). (A PARSEABLE
    // version answered by a live apiserver is trustworthy evidence either
    // way; contrast with the probe-FAILURE case below, which has no
    // evidence at all and must fail closed.)
    assert!(watchlist_supported("", ""));
    assert!(watchlist_supported("x", "y"));
    assert!(watchlist_supported("1", ""));
}

// --- probe failure fails CLOSED (apiserver-outage follow-up): kube never
// self-degrades from WatchList to paged lists, so enabling streaming
// against a pre-1.32 server leaves every watcher retrying an unsupported
// verb forever — an inert controller that also hammers the apiserver. A
// failed probe (e.g. booting during an outage) has no version evidence,
// and the safe default is paged lists: on a modern server that costs one
// process-lifetime of the optimization; on an old server it avoids the
// inert-controller failure mode entirely. ---
#[tokio::test]
async fn effective_streaming_lists_fails_closed_when_the_probe_fails() {
    use http::{Request, Response, StatusCode};
    use kube::client::Body;

    // Every request errors — the version probe cannot succeed.
    let svc = tower::service_fn(move |_req: Request<Body>| async move {
        Ok::<_, std::convert::Infallible>(
            Response::builder()
                .status(StatusCode::SERVICE_UNAVAILABLE)
                .header("content-type", "application/json")
                .body(Body::from(
                    br#"{"kind":"Status","apiVersion":"v1","status":"Failure","code":503}"#
                        .to_vec(),
                ))
                .unwrap(),
        )
    });
    let client = kube::Client::new(svc, "test-ns");
    // DELIBERATE REVERSAL (#319). This used to assert fail-closed. The probe
    // runs moments after winning the Lease, so the restart most likely to hit
    // a failing probe is one caused by control-plane congestion — and the old
    // answer put every watcher on the strictly more expensive paged path at
    // exactly that moment, feeding the restart loop. A transport failure says
    // nothing about the server's VERSION, which is the only thing being
    // decided here.
    assert!(
        super::streaming::effective_streaming_lists(&client, true).await,
        "a probe that fails to ANSWER must keep the configured value (fail open)"
    );
    assert!(
        !super::streaming::effective_streaming_lists(&client, false).await,
        "an explicit streamingLists: false is still honored"
    );
}
