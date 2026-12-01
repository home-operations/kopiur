use super::*;
use k8s_openapi::api::storage::v1::{
    VolumeAttachmentSource, VolumeAttachmentSpec, VolumeAttachmentStatus,
};

use crate::io::{MoverSite, StageCleanup, cleanup_staged_source};

fn va(pv: &str, attached: bool) -> VolumeAttachment {
    VolumeAttachment {
        metadata: ObjectMeta::default(),
        spec: VolumeAttachmentSpec {
            attacher: "csi.example.com".into(),
            node_name: "node-a".into(),
            source: VolumeAttachmentSource {
                persistent_volume_name: Some(pv.into()),
                inline_volume_spec: None,
            },
        },
        status: Some(VolumeAttachmentStatus {
            attached,
            ..Default::default()
        }),
    }
}

fn claim(volume: Option<&str>, annotation: Option<&str>) -> PersistentVolumeClaim {
    let mut meta = serde_json::json!({
        "name": "nightly-src", "namespace": "app", "uid": "pvc-uid",
    });
    if let Some(at) = annotation {
        meta["annotations"] = serde_json::json!({ DETACH_WAIT_STARTED_ANNOTATION: at });
    }
    serde_json::from_value(serde_json::json!({
        "apiVersion": "v1", "kind": "PersistentVolumeClaim",
        "metadata": meta,
        "spec": { "volumeName": volume },
    }))
    .unwrap()
}

// --- pv_has_attachment ---

#[test]
fn an_attached_volume_has_an_attachment() {
    assert!(pv_has_attachment(&[va("pv-1", true)], "pv-1"));
}

/// The provisioner refuses the delete until the object is gone, so a
/// `VolumeAttachment` that already reads `attached: false` still counts.
#[test]
fn a_detaching_attachment_still_counts() {
    let mut detaching = va("pv-1", false);
    detaching.metadata.deletion_timestamp =
        Some(k8s_openapi::apimachinery::pkg::apis::meta::v1::Time(
            k8s_openapi::jiff::Timestamp::UNIX_EPOCH,
        ));
    assert!(pv_has_attachment(&[detaching], "pv-1"));
    let mut no_status = va("pv-1", false);
    no_status.status = None;
    assert!(pv_has_attachment(&[no_status], "pv-1"));
}

#[test]
fn an_attachment_of_another_pv_is_ignored() {
    let mut inline = va("pv-1", true);
    inline.spec.source.persistent_volume_name = None;
    assert!(!pv_has_attachment(&[va("pv-2", true), inline], "pv-1"));
    assert!(!pv_has_attachment(&[], "pv-1"));
}

// --- detach_target ---

#[test]
fn only_a_live_bound_claim_has_a_detach_to_wait_for() {
    assert_eq!(detach_target(&claim(Some("pv-1"), None)), Some("pv-1"));
    assert_eq!(detach_target(&claim(None, None)), None);
    assert_eq!(detach_target(&claim(Some(""), None)), None);
    let mut leaving = claim(Some("pv-1"), None);
    leaving.metadata.deletion_timestamp =
        Some(k8s_openapi::apimachinery::pkg::apis::meta::v1::Time(
            k8s_openapi::jiff::Timestamp::UNIX_EPOCH,
        ));
    assert_eq!(detach_target(&leaving), None);
}

// --- detach_wait_started ---

#[test]
fn the_wait_start_is_read_off_the_annotation() {
    let stamped = claim(Some("pv-1"), Some("1970-01-01T00:16:40Z"));
    assert_eq!(detach_wait_started(&stamped.metadata), Some(1000));
    assert_eq!(
        detach_wait_started(&claim(Some("pv-1"), None).metadata),
        None
    );
    assert_eq!(
        detach_wait_started(&claim(Some("pv-1"), Some("yes")).metadata),
        None,
        "a mark that is not a time is no anchor"
    );
}

// --- detach_wait ---

/// Every read that is not a positive "attached" deletes at once, whatever
/// the anchor says.
#[test]
fn a_read_that_does_not_say_attached_deletes_now() {
    for read in [
        AttachmentRead::Detached,
        AttachmentRead::Forbidden,
        AttachmentRead::Unreadable,
    ] {
        for started in [None, Some(1000), Some(0)] {
            assert_eq!(
                detach_wait(read, started, 1010),
                DetachWait::DeleteNow,
                "{read:?} with anchor {started:?}"
            );
        }
    }
}

#[test]
fn an_attached_volume_waits_inside_the_window_and_times_out_at_its_end() {
    // No anchor yet: the first pass waits (and stamps).
    assert_eq!(
        detach_wait(AttachmentRead::Attached, None, 1000),
        DetachWait::Wait
    );
    let attached = |now| detach_wait(AttachmentRead::Attached, Some(1000), now);
    assert_eq!(attached(1000), DetachWait::Wait);
    assert_eq!(
        attached(1000 + DETACH_WAIT_WINDOW_SECS - 1),
        DetachWait::Wait
    );
    assert_eq!(
        attached(1000 + DETACH_WAIT_WINDOW_SECS),
        DetachWait::TimedOut {
            waited_secs: DETACH_WAIT_WINDOW_SECS
        }
    );
    assert_eq!(attached(5000), DetachWait::TimedOut { waited_secs: 4000 });
}

/// An anchor in the future (the clock moved back) must not start a wait
/// that lasts until the clock catches up.
#[test]
fn an_anchor_in_the_future_ends_the_wait() {
    assert_eq!(
        detach_wait(AttachmentRead::Attached, Some(1000), 999),
        DetachWait::TimedOut { waited_secs: 0 }
    );
}

// --- detach_gate_after_job_delete ---

fn api_error(code: u16) -> kube::Error {
    kube::Error::Api(
        serde_json::from_value(serde_json::json!({
            "kind": "Status", "apiVersion": "v1", "status": "Failure",
            "message": "refused", "reason": "Refused", "code": code,
        }))
        .unwrap(),
    )
}

#[test]
fn only_a_job_known_to_be_gone_lets_the_cleanup_wait() {
    assert_eq!(
        detach_gate_after_job_delete(&Ok::<_, kube::Error>(())),
        DetachGate::Enforce
    );
    assert_eq!(
        detach_gate_after_job_delete::<()>(&Err(api_error(404))),
        DetachGate::Enforce
    );
    for code in [403, 409, 500] {
        assert_eq!(
            detach_gate_after_job_delete::<()>(&Err(api_error(code))),
            DetachGate::Skip,
            "HTTP {code}"
        );
    }
}

// --- mock client ---------------------------------------------------------

use http::{Request, Response, StatusCode};
use kube::Client;
use kube::client::Body;
use std::sync::{Arc, Mutex};

const PVC_PATH: &str = "/api/v1/namespaces/app/persistentvolumeclaims/nightly-src";
const VA_PATH: &str = "/apis/storage.k8s.io/v1/volumeattachments";

/// What the mock cluster answers.
#[derive(Clone)]
struct Cluster {
    /// The staged claim, as the GET returns it.
    claim: PersistentVolumeClaim,
    /// The answer to the `VolumeAttachment` LIST.
    attachments: (StatusCode, serde_json::Value),
    /// The answer to a PATCH of the claim.
    stamp: StatusCode,
}

fn attachments(items: &[VolumeAttachment]) -> (StatusCode, serde_json::Value) {
    (
        StatusCode::OK,
        serde_json::json!({
            "apiVersion": "storage.k8s.io/v1", "kind": "VolumeAttachmentList",
            "metadata": {}, "items": items,
        }),
    )
}

fn status(code: StatusCode) -> (StatusCode, serde_json::Value) {
    (
        code,
        serde_json::json!({
            "kind": "Status", "apiVersion": "v1", "status": "Failure",
            "message": "refused", "reason": "Refused", "code": code.as_u16(),
        }),
    )
}

/// A client over `cluster` that logs every request as `METHOD path?query`.
/// The mover has one pod, `nightly-abcde`; nothing else exists.
fn client(cluster: Cluster, log: Arc<Mutex<Vec<String>>>) -> Client {
    let svc = tower::service_fn(move |req: Request<Body>| {
        let (cluster, log) = (cluster.clone(), log.clone());
        async move {
            let method = req.method().as_str().to_string();
            let path = req.uri().path().to_string();
            log.lock().unwrap().push(format!(
                "{method} {path}?{}",
                req.uri().query().unwrap_or_default()
            ));
            let ok = |v: serde_json::Value| (StatusCode::OK, v);
            let (code, json) = match (method.as_str(), path.as_str()) {
                ("GET", PVC_PATH) => ok(serde_json::to_value(&cluster.claim).unwrap()),
                ("PATCH", PVC_PATH) if cluster.stamp != StatusCode::OK => status(cluster.stamp),
                ("PATCH" | "DELETE", PVC_PATH) => ok(serde_json::to_value(&cluster.claim).unwrap()),
                ("GET", VA_PATH) => cluster.attachments,
                ("GET", "/api/v1/namespaces/app/pods") => ok(serde_json::json!({
                    "apiVersion": "v1", "kind": "PodList", "metadata": {},
                    "items": [{ "metadata": { "name": "nightly-abcde", "namespace": "app" } }],
                })),
                ("DELETE", "/api/v1/namespaces/app/pods/nightly-abcde") => ok(serde_json::json!({
                    "apiVersion": "v1", "kind": "Pod",
                    "metadata": { "name": "nightly-abcde" },
                })),
                ("PATCH", "/api/v1/persistentvolumes/pv-1") => ok(serde_json::json!({
                    "apiVersion": "v1", "kind": "PersistentVolume",
                    "metadata": { "name": "pv-1" },
                })),
                _ => status(StatusCode::NOT_FOUND),
            };
            Ok::<_, std::convert::Infallible>(
                Response::builder()
                    .status(code)
                    .header("content-type", "application/json")
                    .body(Body::from(serde_json::to_vec(&json).unwrap()))
                    .unwrap(),
            )
        }
    });
    Client::new(svc, "app")
}

fn attached_cluster() -> Cluster {
    Cluster {
        claim: claim(Some("pv-1"), None),
        attachments: attachments(&[va("pv-1", true)]),
        stamp: StatusCode::OK,
    }
}

/// One `cleanup_staged_source` of the in-namespace Snapshot `app/nightly`.
async fn cleanup(cluster: Cluster, gate: DetachGate) -> (StageCleanup, Vec<String>) {
    let log = Arc::new(Mutex::new(Vec::new()));
    let client = client(cluster, log.clone());
    let stage = cleanup_staged_source(
        &client,
        "app",
        "nightly",
        None,
        &MoverSite::InNamespace,
        "snapshot-uid",
        gate,
    )
    .await
    .expect("cleanup");
    let log = log.lock().unwrap().clone();
    (stage, log)
}

fn position(log: &[String], method: &str, path: &str) -> Option<usize> {
    log.iter()
        .position(|l| l.starts_with(&format!("{method} {path}?")))
}

/// The regression of #784: while a `VolumeAttachment` names the staged PV,
/// the cleanup comes back later and has deleted nothing but the mover pod.
/// Neither the reclaim patch nor the `VolumeSnapshot` cleanup may run ahead
/// of the claim.
#[tokio::test]
async fn an_attached_volume_holds_the_claim_and_everything_after_it() {
    let (stage, log) = cleanup(attached_cluster(), DetachGate::Enforce).await;
    assert_eq!(stage, StageCleanup::Retry);
    let pod_deleted = position(&log, "DELETE", "/api/v1/namespaces/app/pods/nightly-abcde")
        .unwrap_or_else(|| panic!("the mover pod is deleted first: {log:?}"));
    let listed = position(&log, "GET", VA_PATH)
        .unwrap_or_else(|| panic!("the attachments are read: {log:?}"));
    assert!(pod_deleted < listed, "{log:?}");
    assert!(
        log[listed].contains("resourceVersion=0"),
        "the poll is served from the watch cache: {}",
        log[listed]
    );
    assert!(
        position(&log, "PATCH", PVC_PATH).is_some(),
        "the start of the wait is stamped on the claim: {log:?}"
    );
    assert!(
        position(&log, "DELETE", PVC_PATH).is_none(),
        "the claim is not deleted: {log:?}"
    );
    assert!(
        position(&log, "PATCH", "/api/v1/persistentvolumes/pv-1").is_none(),
        "the PV is not patched: {log:?}"
    );
    assert!(
        !log.iter().any(|l| l.contains("volumesnapshots")),
        "the VolumeSnapshot is not touched: {log:?}"
    );
}

#[tokio::test]
async fn a_detached_volume_is_reclaimed_and_its_claim_deleted() {
    let (stage, log) = cleanup(
        Cluster {
            attachments: attachments(&[va("pv-2", true)]),
            ..attached_cluster()
        },
        DetachGate::Enforce,
    )
    .await;
    assert_eq!(stage, StageCleanup::Complete);
    let patched = position(&log, "PATCH", "/api/v1/persistentvolumes/pv-1")
        .unwrap_or_else(|| panic!("the PV is patched to Delete: {log:?}"));
    let deleted = position(&log, "DELETE", PVC_PATH)
        .unwrap_or_else(|| panic!("the claim is deleted: {log:?}"));
    assert!(patched < deleted, "{log:?}");
    assert!(
        position(&log, "PATCH", PVC_PATH).is_none(),
        "no wait, no stamp: {log:?}"
    );
}

/// A namespaced install cannot list `VolumeAttachment`s. The cleanup then
/// behaves as it did before the wait existed.
#[tokio::test]
async fn a_forbidden_or_failed_list_deletes_the_claim() {
    for code in [StatusCode::FORBIDDEN, StatusCode::INTERNAL_SERVER_ERROR] {
        let (stage, log) = cleanup(
            Cluster {
                attachments: status(code),
                ..attached_cluster()
            },
            DetachGate::Enforce,
        )
        .await;
        assert_eq!(stage, StageCleanup::Complete, "HTTP {code}");
        assert!(position(&log, "DELETE", PVC_PATH).is_some(), "{log:?}");
    }
}

/// A mover Job that may still be live replaces the pod the cleanup
/// deletes, so the wait is skipped: no list, and the claim is deleted.
#[tokio::test]
async fn a_job_that_may_be_live_skips_the_wait() {
    let (stage, log) = cleanup(attached_cluster(), DetachGate::Skip).await;
    assert_eq!(stage, StageCleanup::Complete);
    assert!(position(&log, "GET", VA_PATH).is_none(), "{log:?}");
    assert!(position(&log, "DELETE", PVC_PATH).is_some(), "{log:?}");
}

/// A wait without a recorded start would have no deadline.
#[tokio::test]
async fn a_stamp_that_cannot_be_written_deletes_the_claim() {
    let (stage, log) = cleanup(
        Cluster {
            stamp: StatusCode::FORBIDDEN,
            ..attached_cluster()
        },
        DetachGate::Enforce,
    )
    .await;
    assert_eq!(stage, StageCleanup::Complete);
    assert!(position(&log, "DELETE", PVC_PATH).is_some(), "{log:?}");
}

/// The steady state costs no list: an unbound claim, or one whose delete
/// was already issued, is not waited for.
#[tokio::test]
async fn an_unbound_or_leaving_claim_reads_no_attachments() {
    let mut leaving = claim(Some("pv-1"), None);
    leaving.metadata.deletion_timestamp =
        Some(k8s_openapi::apimachinery::pkg::apis::meta::v1::Time(
            k8s_openapi::jiff::Timestamp::UNIX_EPOCH,
        ));
    for claim in [claim(None, None), leaving] {
        let (stage, log) = cleanup(
            Cluster {
                claim,
                ..attached_cluster()
            },
            DetachGate::Enforce,
        )
        .await;
        assert_eq!(stage, StageCleanup::Complete);
        assert!(position(&log, "GET", VA_PATH).is_none(), "{log:?}");
    }
}

/// The gate itself, with the clock injected: inside the window a stamped
/// claim waits without being stamped again, and past it the wait is over.
#[tokio::test]
async fn a_stamped_claim_waits_until_the_window_ends() {
    let stamped = claim(Some("pv-1"), Some("1970-01-01T00:16:40Z"));
    let cluster = Cluster {
        claim: stamped.clone(),
        ..attached_cluster()
    };
    for (now, want) in [
        (1005, DetachWait::Wait),
        (
            1000 + DETACH_WAIT_WINDOW_SECS,
            DetachWait::TimedOut {
                waited_secs: DETACH_WAIT_WINDOW_SECS,
            },
        ),
    ] {
        let log = Arc::new(Mutex::new(Vec::new()));
        let client = client(cluster.clone(), log.clone());
        let pvcs: Api<PersistentVolumeClaim> = Api::namespaced(client.clone(), "app");
        assert_eq!(claim_detach_gate(&client, &pvcs, &stamped, now).await, want);
        let log = log.lock().unwrap().clone();
        assert!(
            position(&log, "PATCH", PVC_PATH).is_none(),
            "an existing stamp is kept: {log:?}"
        );
    }
}
