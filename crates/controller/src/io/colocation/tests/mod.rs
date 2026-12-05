use super::*;
use k8s_openapi::api::core::v1::{
    NodeSelectorRequirement, NodeSelectorTerm, PersistentVolumeClaimVolumeSource, PodSpec,
    PodStatus, Volume, VolumeNodeAffinity,
};
use k8s_openapi::api::storage::v1::{
    VolumeAttachmentSource, VolumeAttachmentSpec, VolumeAttachmentStatus,
};
use k8s_openapi::apimachinery::pkg::apis::meta::v1::ObjectMeta;
use kube::ResourceExt;

mod unbound;

fn facts(access: AccessClass, node: Option<&str>, held: bool) -> SourceFacts {
    SourceFacts {
        access,
        node: node.map(|n| NodePin::Hostname(n.to_string())),
        tolerations: Vec::new(),
        held_by_pod: held,
        binding: ClaimBinding::Bound,
    }
}

// --- classify_access ---

#[test]
fn classify_access_precedence() {
    assert_eq!(
        classify_access(&["ReadWriteMany".into()]),
        AccessClass::Shareable
    );
    assert_eq!(
        classify_access(&["ReadOnlyMany".into()]),
        AccessClass::Shareable
    );
    // RWX wins even if RWO is also listed (volume is genuinely multi-node).
    assert_eq!(
        classify_access(&["ReadWriteOnce".into(), "ReadWriteMany".into()]),
        AccessClass::Shareable
    );
    assert_eq!(
        classify_access(&["ReadWriteOncePod".into()]),
        AccessClass::Rwop
    );
    assert_eq!(classify_access(&["ReadWriteOnce".into()]), AccessClass::Rwo);
    // Empty/unknown → conservative RWO.
    assert_eq!(classify_access(&[]), AccessClass::Rwo);
}

// --- decide_colocation: the full matrix ---

#[test]
fn decide_shareable_is_free_in_every_mode() {
    for mode in [
        SourceColocationMode::Auto,
        SourceColocationMode::Required,
        SourceColocationMode::Disabled,
    ] {
        assert_eq!(
            decide_colocation(mode, &facts(AccessClass::Shareable, None, false), "ns/p"),
            ColocationDecision::Free
        );
    }
}

#[test]
fn decide_disabled_is_always_free() {
    assert_eq!(
        decide_colocation(
            SourceColocationMode::Disabled,
            &facts(AccessClass::Rwo, Some("node-a"), true),
            "ns/p"
        ),
        ColocationDecision::Free
    );
}

#[test]
fn decide_rwo_with_node_pins() {
    let mut f = facts(AccessClass::Rwo, Some("node-a"), true);
    f.tolerations = vec![Toleration {
        key: Some("dedicated".into()),
        ..Default::default()
    }];
    let d = decide_colocation(SourceColocationMode::Auto, &f, "ns/p");
    assert_eq!(
        d,
        ColocationDecision::Pin {
            node: NodePin::Hostname("node-a".into()),
            tolerations: f.tolerations.clone(),
        }
    );
}

#[test]
fn decide_rwo_no_node_auto_is_free_required_fails() {
    let f = facts(AccessClass::Rwo, None, false);
    assert_eq!(
        decide_colocation(SourceColocationMode::Auto, &f, "ns/p"),
        ColocationDecision::Free
    );
    match decide_colocation(SourceColocationMode::Required, &f, "ns/p") {
        ColocationDecision::MissingNode(msg) => {
            assert!(msg.contains("ns/p"), "names the PVC");
            assert!(msg.contains("ReadWriteOnce"), "explains why");
            assert!(msg.contains("ReadWriteMany"), "offers a fix");
        }
        other => panic!("expected MissingNode, got {other:?}"),
    }
}

#[test]
fn decide_rwop_held_fails_unheld_is_free() {
    match decide_colocation(
        SourceColocationMode::Auto,
        &facts(AccessClass::Rwop, Some("node-a"), true),
        "ns/p",
    ) {
        ColocationDecision::RwopHeld(msg) => {
            assert!(msg.contains("ReadWriteOncePod"));
            assert!(msg.contains("scale the workload down"));
        }
        other => panic!("expected RwopHeld, got {other:?}"),
    }
    // Required behaves the same for a held RWOP.
    assert!(matches!(
        decide_colocation(
            SourceColocationMode::Required,
            &facts(AccessClass::Rwop, None, true),
            "ns/p"
        ),
        ColocationDecision::RwopHeld(_)
    ));
    // Unheld RWOP: the mover is the sole pod → free.
    assert_eq!(
        decide_colocation(
            SourceColocationMode::Auto,
            &facts(AccessClass::Rwop, None, false),
            "ns/p"
        ),
        ColocationDecision::Free
    );
}

// --- pod selection ---

fn pod_with_claim(name: &str, claim: Option<&str>, phase: &str, node: Option<&str>) -> Pod {
    let volumes = claim.map(|c| {
        vec![Volume {
            name: "data".into(),
            persistent_volume_claim: Some(PersistentVolumeClaimVolumeSource {
                claim_name: c.into(),
                read_only: None,
            }),
            ..Default::default()
        }]
    });
    Pod {
        metadata: ObjectMeta {
            name: Some(name.into()),
            ..Default::default()
        },
        spec: Some(PodSpec {
            volumes,
            node_name: node.map(str::to_string),
            ..Default::default()
        }),
        status: Some(PodStatus {
            phase: Some(phase.into()),
            ..Default::default()
        }),
    }
}

#[test]
fn pick_holder_prefers_running_mounter() {
    let pods = vec![
        pod_with_claim("other", Some("different"), "Running", Some("node-x")),
        pod_with_claim("pending", Some("data-pvc"), "Pending", None),
        pod_with_claim("app", Some("data-pvc"), "Running", Some("node-a")),
    ];
    let holder = pick_holder_pod(&pods, "data-pvc").expect("a holder");
    assert_eq!(holder.name_any(), "app");
    assert_eq!(
        holder.spec.as_ref().unwrap().node_name.as_deref(),
        Some("node-a")
    );
}

#[test]
fn pick_holder_falls_back_to_first_mounter() {
    let pods = vec![pod_with_claim("pending", Some("data-pvc"), "Pending", None)];
    assert_eq!(
        pick_holder_pod(&pods, "data-pvc").map(|p| p.name_any()),
        Some("pending".into())
    );
    // No mounter at all.
    assert!(pick_holder_pod(&pods, "other-pvc").is_none());
}

// --- PV nodeAffinity extraction ---

#[test]
fn pv_hostname_from_affinity_reads_first_in_value() {
    let pv = PersistentVolume {
        spec: Some(k8s_openapi::api::core::v1::PersistentVolumeSpec {
            node_affinity: Some(VolumeNodeAffinity {
                required: Some(k8s_openapi::api::core::v1::NodeSelector {
                    node_selector_terms: vec![NodeSelectorTerm {
                        match_expressions: Some(vec![NodeSelectorRequirement {
                            key: HOSTNAME_LABEL.into(),
                            operator: "In".into(),
                            values: Some(vec!["node-local".into()]),
                        }]),
                        ..Default::default()
                    }],
                }),
            }),
            ..Default::default()
        }),
        ..Default::default()
    };
    assert_eq!(pv_hostname_from_affinity(&pv), Some("node-local".into()));
    // No affinity → None.
    assert_eq!(
        pv_hostname_from_affinity(&PersistentVolume::default()),
        None
    );
}

// --- VolumeAttachment selection ---

fn va(pv: &str, node: &str, attached: bool) -> VolumeAttachment {
    VolumeAttachment {
        metadata: ObjectMeta::default(),
        spec: VolumeAttachmentSpec {
            attacher: "csi.example.com".into(),
            node_name: node.into(),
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

#[test]
fn attached_node_picks_the_attached_one() {
    let list = vec![
        va("pv-1", "node-old", false), // detaching
        va("pv-1", "node-new", true),  // current
        va("pv-2", "node-z", true),    // different PV
    ];
    assert_eq!(
        attached_node_from_list(&list, "pv-1"),
        Some("node-new".into())
    );
    // No attached match → None.
    assert_eq!(attached_node_from_list(&list, "pv-3"), None);
}

// --- apply_colocation merge ---

#[test]
fn apply_pin_merges_affinity_and_tolerations() {
    let holder_tol = Toleration {
        key: Some("dedicated".into()),
        value: Some("db".into()),
        ..Default::default()
    };
    let (affinity, tolerations) = apply_colocation(
        ColocationDecision::Pin {
            node: NodePin::Hostname("node-a".into()),
            tolerations: vec![holder_tol.clone()],
        },
        None,
        None,
    )
    .expect("pin is not an error");
    // Hostname pin present.
    let terms = affinity
        .unwrap()
        .node_affinity
        .unwrap()
        .required_during_scheduling_ignored_during_execution
        .unwrap()
        .node_selector_terms;
    assert_eq!(terms.len(), 1);
    // Holder toleration carried over.
    assert_eq!(tolerations, Some(vec![holder_tol]));
}

#[test]
fn apply_free_passes_base_through() {
    let base_tol = vec![Toleration {
        key: Some("base".into()),
        ..Default::default()
    }];
    let (affinity, tolerations) =
        apply_colocation(ColocationDecision::Free, None, Some(base_tol.clone())).unwrap();
    assert!(affinity.is_none());
    assert_eq!(tolerations, Some(base_tol));
}

#[test]
fn apply_failures_classify_correctly() {
    assert!(matches!(
        apply_colocation(ColocationDecision::MissingNode("m".into()), None, None),
        Err(Error::MissingDependency(_))
    ));
    assert!(matches!(
        apply_colocation(ColocationDecision::RwopHeld("m".into()), None, None),
        Err(Error::Validation(_))
    ));
}

// --- resolve_source_colocation: the 404 → typed-absence mapping ---------
//
// A missing PVC used to be flattened into `Error::MissingDependency`
// (Transient) INSIDE this helper, so every caller inherited a 30-60s
// retry-forever loop (issue #382). The helper now returns a typed
// [`ColocationOutcome::SourcePvcAbsent`] and each caller decides. Mock kube
// client via the repo's `tower::service_fn` pattern (context.rs).

use std::sync::{Arc, Mutex};

use http::{Request, Response, StatusCode};
use kube::Client;
use kube::client::Body;

/// A kube `Client` that records request paths and answers PVC GETs with
/// `pvc_response` (status, body); everything else 200 `{}`.
fn pvc_client(
    log: Arc<Mutex<Vec<String>>>,
    pvc_status: StatusCode,
    pvc_body: serde_json::Value,
) -> Client {
    let svc = tower::service_fn(move |req: Request<Body>| {
        let log = log.clone();
        let pvc_body = pvc_body.clone();
        async move {
            let path = req.uri().path().to_string();
            log.lock().unwrap().push(path.clone());
            let (status, body) = if path.contains("/persistentvolumeclaims/") {
                (pvc_status, pvc_body.to_string().into_bytes())
            } else {
                (StatusCode::OK, b"{\"items\":[]}".to_vec())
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

fn not_found_status() -> serde_json::Value {
    serde_json::json!({
        "kind": "Status",
        "apiVersion": "v1",
        "status": "Failure",
        "reason": "NotFound",
        "code": 404
    })
}

#[tokio::test]
async fn a_404_on_the_pvc_maps_to_the_typed_absence_not_an_error() {
    let log = Arc::new(Mutex::new(Vec::new()));
    let client = pvc_client(log, StatusCode::NOT_FOUND, not_found_status());
    let outcome = resolve_source_colocation(&client, "app", "data", SourceColocationMode::Auto)
        .await
        .expect("absence is an OUTCOME for the caller to map, never an Err here");
    assert_eq!(
        outcome,
        ColocationOutcome::SourcePvcAbsent {
            namespace: "app".into(),
            name: "data".into(),
        }
    );
}

#[tokio::test]
async fn disabled_mode_short_circuits_with_zero_cluster_io() {
    let log = Arc::new(Mutex::new(Vec::new()));
    let client = pvc_client(log.clone(), StatusCode::NOT_FOUND, not_found_status());
    let outcome = resolve_source_colocation(&client, "app", "data", SourceColocationMode::Disabled)
        .await
        .expect("Disabled never errors");
    assert_eq!(
        outcome,
        ColocationOutcome::Resolved(ColocationDecision::Free)
    );
    assert!(
        log.lock().unwrap().is_empty(),
        "Disabled must not read the cluster at all"
    );
}

#[tokio::test]
async fn a_present_shareable_pvc_resolves_free() {
    let log = Arc::new(Mutex::new(Vec::new()));
    let pvc = serde_json::json!({
        "apiVersion": "v1",
        "kind": "PersistentVolumeClaim",
        "metadata": { "name": "data", "namespace": "app" },
        "spec": { "accessModes": ["ReadWriteMany"] },
        "status": { "accessModes": ["ReadWriteMany"] }
    });
    let client = pvc_client(log, StatusCode::OK, pvc);
    let outcome = resolve_source_colocation(&client, "app", "data", SourceColocationMode::Auto)
        .await
        .expect("a healthy read resolves");
    assert_eq!(
        outcome,
        ColocationOutcome::Resolved(ColocationDecision::Free)
    );
}

#[test]
fn union_tolerations_dedups() {
    let a = Toleration {
        key: Some("a".into()),
        ..Default::default()
    };
    let b = Toleration {
        key: Some("b".into()),
        ..Default::default()
    };
    // base [a] + extra [a, b] → [a, b] (a not doubled).
    assert_eq!(
        union_tolerations(Some(vec![a.clone()]), vec![a.clone(), b.clone()]),
        Some(vec![a.clone(), b])
    );
    // empty extra → base unchanged (even None).
    assert_eq!(union_tolerations(None, vec![]), None);
}

#[test]
fn pick_holder_pod_keeps_kopiur_mover_and_is_order_independent() {
    // A live prior mover genuinely holds the RWO attach node: it stays eligible.
    let mut mover = pod_with_claim("a-mover", Some("data-pvc"), "Running", Some("node-m"));
    mover.metadata.labels = Some(std::collections::BTreeMap::from([(
        "app.kubernetes.io/managed-by".to_string(),
        "kopiur".to_string(),
    )]));
    let app = pod_with_claim("b-app", Some("data-pvc"), "Running", Some("node-a"));
    let pending = pod_with_claim("0-pending", Some("data-pvc"), "Pending", None);
    for pods in [
        vec![app.clone(), pending.clone(), mover.clone()],
        vec![mover.clone(), app.clone(), pending.clone()],
        vec![pending, mover, app],
    ] {
        let holder = pick_holder_pod(&pods, "data-pvc").expect("a holder");
        assert_eq!(holder.name_any(), "a-mover", "Running first, then by name");
    }
}
