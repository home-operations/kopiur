use super::*;
use k8s_openapi::api::core::v1::{Container, PersistentVolumeClaimVolumeSource, PodSpec, Volume};
use k8s_openapi::apimachinery::pkg::apis::meta::v1::ObjectMeta;

mod backup_root;
mod inherit;
mod restore_direction;
mod uid_verdicts;

fn sc(uid: Option<i64>, gid: Option<i64>, non_root: Option<bool>) -> SecurityContext {
    SecurityContext {
        run_as_user: uid,
        run_as_group: gid,
        run_as_non_root: non_root,
        ..Default::default()
    }
}

fn psc(uid: Option<i64>, fs_group: Option<i64>, supp: Vec<i64>) -> PodSecurityContext {
    PodSecurityContext {
        run_as_user: uid,
        fs_group,
        supplemental_groups: if supp.is_empty() { None } else { Some(supp) },
        ..Default::default()
    }
}

/// Build a pod with one main container running as `uid`/`gid`, pod fsGroup `fs_group`,
/// mounting `claim`.
fn pod(name: &str, ns: &str, uid: Option<i64>, fs_group: Option<i64>, claim: &str) -> Pod {
    Pod {
        metadata: ObjectMeta {
            name: Some(name.into()),
            namespace: Some(ns.into()),
            ..Default::default()
        },
        spec: Some(PodSpec {
            security_context: Some(PodSecurityContext {
                fs_group,
                ..Default::default()
            }),
            containers: vec![Container {
                name: "app".into(),
                security_context: Some(sc(uid, None, uid.map(|u| u != 0))),
                ..Default::default()
            }],
            volumes: Some(vec![Volume {
                name: "data".into(),
                persistent_volume_claim: Some(PersistentVolumeClaimVolumeSource {
                    claim_name: claim.into(),
                    read_only: None,
                }),
                ..Default::default()
            }]),
            ..Default::default()
        }),
        ..Default::default()
    }
}

/// A root container context adding `caps` on top of the hardened `drop: [ALL]`.
fn root_with(caps: &[&str]) -> SecurityContext {
    SecurityContext {
        capabilities: Some(k8s_openapi::api::core::v1::Capabilities {
            add: Some(caps.iter().map(|c| c.to_string()).collect()),
            drop: Some(vec!["ALL".into()]),
        }),
        ..sc(Some(0), None, Some(false))
    }
}

// --- pod predicates (pods.rs) -------------------------------------------------

fn phased(name: &str, phase: Option<&str>) -> Pod {
    Pod {
        metadata: ObjectMeta {
            name: Some(name.into()),
            namespace: Some("ns".into()),
            ..Default::default()
        },
        status: phase.map(|p| k8s_openapi::api::core::v1::PodStatus {
            phase: Some(p.into()),
            ..Default::default()
        }),
        ..Default::default()
    }
}

#[test]
fn pod_is_running_table() {
    assert!(pod_is_running(&phased("a", Some("Running"))));
    assert!(!pod_is_running(&phased("a", Some("Pending"))));
    assert!(!pod_is_running(&phased("a", Some("Succeeded"))));
    assert!(!pod_is_running(&phased("a", None)));
}

#[test]
fn sort_running_first_orders_by_phase_then_namespace_and_name() {
    let (b_run, a_pend, c_run) = (
        phased("b", Some("Running")),
        phased("a", Some("Pending")),
        phased("c", Some("Running")),
    );
    let mut pods = vec![&c_run, &a_pend, &b_run];
    sort_running_first(&mut pods);
    let names: Vec<_> = pods
        .iter()
        .map(|p| p.metadata.name.as_deref().unwrap())
        .collect();
    assert_eq!(names, ["b", "c", "a"]);
}
