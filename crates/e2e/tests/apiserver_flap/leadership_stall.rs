//! An apiserver stall shorter than the lease: the leader keeps its lease.

use super::*;

/// The apiserver STALLS (SIGSTOP) rather than dying, for a hold that fits inside
/// the renew window — leadership must be RETAINED.
///
/// This is the #319 reproducer the kill-based scenario above structurally cannot
/// be. Killing the apiserver drops connections, so the client sees a fast error,
/// and the pre-fix renew loop retried fast errors correctly. A *stalled*
/// apiserver keeps the connection open and answers nothing, and the pre-fix loop
/// spent its entire abdication budget on that one attempt — every occurrence was
/// fatal. In production that was ~15 process suicides a day off ordinary API
/// latency.
///
/// Unlike the flap scenario, this one asserts **zero** disruption: no
/// abdication, no lease transition, no restart. A hold of `STALL_HOLD` is longer
/// than the retry cadence and than any healthy call, but inside the renew
/// window, so a correct leader rides it out with retries to spare.
#[tokio::test]
#[ignore = "requires the e2e harness (mise run //crates/e2e:test)"]
async fn controller_retains_leadership_across_an_apiserver_stall() {
    /// Long enough that a single attempt cannot span it, short enough to sit
    /// inside the 10s renew window with retry room.
    const STALL_HOLD: Duration = Duration::from_secs(7);

    let Some(world) = World::connect().await else {
        return;
    };
    let client = world.client();
    let pods: Api<Pod> = Api::namespaced(client.clone(), E2E_NAMESPACE);
    let leases: Api<Lease> = Api::namespaced(client.clone(), E2E_NAMESPACE);

    // Baseline AFTER the controller is settled and leading, so a transition
    // from an unrelated earlier restart is not attributed to the stall.
    let (pod, restarts_before) = wait_until(
        "a controller pod is Running before the stall",
        default_timeout(),
        poll_interval(),
        || async {
            Ok(controller_pod(&pods)
                .await
                .ok()
                .flatten()
                .filter(|(name, _)| name.starts_with(CONTROLLER_POD_PREFIX)))
        },
    )
    .await
    .expect("a controller pod must be Running before the stall");
    let transitions_before = lease_transitions(&leases)
        .await
        .expect("read baseline lease transitions");
    // `controller_logs` includes the previous container's log too, so an
    // abdication from an earlier scenario in this shard (the flap test rides
    // its outage out by abdicating) would otherwise be blamed on this stall.
    // Count abdications now and require the count not to grow.
    let abdications_before = controller_logs(&pods, &pod)
        .await
        .expect("read controller logs before the stall")
        .matches("abdicating")
        .count();
    eprintln!(
        "[stall] baseline: pod={pod} restarts={restarts_before} \
         lease_transitions={transitions_before} abdications={abdications_before}"
    );

    kopiur_e2e::stall_apiserver(STALL_HOLD)
        .await
        .expect("SIGSTOP/SIGCONT the kind node's kube-apiserver");

    // Give the election a few renew rounds on the far side of the stall, so a
    // late abdication cannot slip past the assertions below.
    tokio::time::sleep(Duration::from_secs(20)).await;

    let transitions_after = lease_transitions(&leases)
        .await
        .expect("read lease transitions after the stall");
    assert_eq!(
        transitions_after, transitions_before,
        "the leader Lease changed hands across a {STALL_HOLD:?} stall that fits inside the \
         renew window — the renew round is not retrying (this is #319: the abdication budget \
         being spent by a single attempt)"
    );

    let (pod_after, restarts_after) = controller_pod(&pods)
        .await
        .expect("read controller pod after the stall")
        .expect("a controller pod must still be Running after the stall");
    assert_eq!(
        pod_after, pod,
        "the controller pod was replaced across a survivable apiserver stall"
    );
    assert_eq!(
        restarts_after, restarts_before,
        "the controller restarted across a {STALL_HOLD:?} stall it should have ridden out"
    );

    let logs = controller_logs(&pods, &pod)
        .await
        .expect("read controller logs after the stall");
    assert_eq!(
        logs.matches("abdicating").count(),
        abdications_before,
        "the controller abdicated across a survivable stall; log tail:\n{}",
        logs.lines().rev().take(40).collect::<Vec<_>>().join("\n")
    );
    eprintln!("[stall] leadership retained across a {STALL_HOLD:?} apiserver stall");
}
