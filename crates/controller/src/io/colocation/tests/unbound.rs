//! #832: an unbound late-binding claim has no volume to Multi-Attach, so
//! `sourceColocation.mode: Required` must not refuse it (the refusal requeued
//! forever: the mover is the claim's first consumer, so no node could ever
//! appear). A bound volume with an unknown node stays refused.

use super::*;

fn unbound(held: bool) -> SourceFacts {
    SourceFacts {
        binding: ClaimBinding::Unbound,
        ..facts(AccessClass::Rwo, None, held)
    }
}

#[test]
fn required_lets_an_unbound_unheld_claim_go_free() {
    assert_eq!(
        decide_colocation(SourceColocationMode::Required, &unbound(false), "ns/p"),
        ColocationDecision::Free
    );
    assert_eq!(
        decide_colocation(SourceColocationMode::Auto, &unbound(false), "ns/p"),
        ColocationDecision::Free
    );
}

#[test]
fn required_still_refuses_what_could_multi_attach() {
    // A bound volume on a node Kopiur could not see.
    assert!(matches!(
        decide_colocation(
            SourceColocationMode::Required,
            &facts(AccessClass::Rwo, None, false),
            "ns/p"
        ),
        ColocationDecision::MissingNode(_)
    ));
    // An unbound claim a not-yet-scheduled pod is about to take.
    assert!(matches!(
        decide_colocation(SourceColocationMode::Required, &unbound(true), "ns/p"),
        ColocationDecision::MissingNode(_)
    ));
}

#[test]
fn an_unbound_claim_with_a_known_node_still_pins() {
    let f = SourceFacts {
        node: Some(NodePin::Hostname("node-b".into())),
        ..unbound(false)
    };
    for mode in [SourceColocationMode::Auto, SourceColocationMode::Required] {
        assert_eq!(
            decide_colocation(mode, &f, "ns/p"),
            ColocationDecision::Pin {
                node: NodePin::Hostname("node-b".into()),
                tolerations: Vec::new()
            }
        );
    }
}

fn claim(volume_name: Option<&str>, selected_node: Option<&str>) -> PersistentVolumeClaim {
    let mut meta = ObjectMeta {
        name: Some("data".into()),
        namespace: Some("app".into()),
        ..Default::default()
    };
    if let Some(n) = selected_node {
        meta.annotations = Some(
            [(SELECTED_NODE_ANNOTATION.to_string(), n.to_string())]
                .into_iter()
                .collect(),
        );
    }
    PersistentVolumeClaim {
        metadata: meta,
        spec: Some(k8s_openapi::api::core::v1::PersistentVolumeClaimSpec {
            access_modes: Some(vec!["ReadWriteOnce".into()]),
            volume_name: volume_name.map(str::to_string),
            ..Default::default()
        }),
        ..Default::default()
    }
}

#[test]
fn binding_reads_the_volume_name() {
    assert_eq!(
        ClaimBinding::of(&claim(Some("pv-1"), None)),
        ClaimBinding::Bound
    );
    assert_eq!(ClaimBinding::of(&claim(None, None)), ClaimBinding::Unbound);
    assert_eq!(
        ClaimBinding::of(&claim(Some(""), None)),
        ClaimBinding::Unbound
    );
}

#[test]
fn selected_node_reads_the_scheduler_annotation() {
    assert_eq!(
        selected_node(&claim(None, Some("node-c"))),
        Some("node-c".into())
    );
    assert_eq!(selected_node(&claim(None, Some(""))), None);
    assert_eq!(selected_node(&claim(None, None)), None);
}

async fn resolve(pvc: PersistentVolumeClaim, mode: SourceColocationMode) -> ColocationOutcome {
    let log = Arc::new(Mutex::new(Vec::new()));
    let body = serde_json::to_value(&pvc).expect("serialize claim");
    let client = pvc_client(log, StatusCode::OK, body);
    resolve_source_colocation(&client, "app", "data", mode)
        .await
        .expect("a healthy read resolves")
}

#[tokio::test]
async fn issue_832_required_resolves_an_unbound_wffc_claim_free_end_to_end() {
    // Through the real resolver (PVC GET + pod list): before the fix this was
    // MissingNode → MissingDependency → a requeue loop with no way out.
    assert_eq!(
        resolve(claim(None, None), SourceColocationMode::Required).await,
        ColocationOutcome::Resolved(ColocationDecision::Free)
    );
}

#[tokio::test]
async fn an_unbound_claim_already_scheduled_pins_to_its_selected_node() {
    for mode in [SourceColocationMode::Auto, SourceColocationMode::Required] {
        assert_eq!(
            resolve(claim(None, Some("node-c")), mode).await,
            ColocationOutcome::Resolved(ColocationDecision::Pin {
                node: NodePin::Name("node-c".into()),
                tolerations: Vec::new()
            }),
            "{mode:?}"
        );
    }
}

#[tokio::test]
async fn a_bound_claim_with_no_discoverable_node_is_still_refused_under_required() {
    // The PV GET answers `{}` (no nodeAffinity) and the VolumeAttachment list is
    // empty, so no node is found for a volume that does exist.
    let outcome = resolve(claim(Some("pv-1"), None), SourceColocationMode::Required).await;
    assert!(
        matches!(
            outcome,
            ColocationOutcome::Resolved(ColocationDecision::MissingNode(_))
        ),
        "{outcome:?}"
    );
}
