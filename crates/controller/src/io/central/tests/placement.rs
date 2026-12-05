//! #832: a recipe's tolerations widen where an operator-namespace pod may run,
//! so under Central execution they are refused — never silently dropped —
//! while narrowing placement (nodeSelector/affinity) is honored.

use super::*;
use k8s_openapi::api::core::v1::Toleration;
use kopiur_api::common::MoverSpec;
use std::collections::BTreeMap;

fn tol() -> Toleration {
    Toleration {
        key: Some("node-role.kubernetes.io/control-plane".into()),
        operator: Some("Exists".into()),
        effect: Some("NoSchedule".into()),
        ..Default::default()
    }
}

#[test]
fn central_refuses_recipe_tolerations_with_an_actionable_message() {
    let spec = MoverSpec {
        tolerations: Some(vec![tol()]),
        ..Default::default()
    };
    let msg = central_recipe_tolerations_refusal(Some(&spec), "Restore `app/r`", "kopiur")
        .expect("refused");
    assert!(msg.contains("Restore `app/r`"), "{msg}");
    assert!(msg.contains("`kopiur`"), "{msg}");
    assert!(msg.contains("moverDefaults.tolerations"), "{msg}");
    let err = refuse_central_recipe_tolerations(Some(&spec), "Restore `app/r`", Some("kopiur"))
        .expect_err("a central run with recipe tolerations is refused");
    assert!(matches!(err, Error::Validation(_)), "{err:?}");
}

#[test]
fn in_namespace_runs_keep_their_tolerations() {
    let spec = MoverSpec {
        tolerations: Some(vec![tol()]),
        ..Default::default()
    };
    refuse_central_recipe_tolerations(Some(&spec), "Restore `app/r`", None)
        .expect("in-namespace placement is the tenant's own business");
}

#[test]
fn central_honors_narrowing_placement_and_an_explicit_empty_list() {
    let narrowing = MoverSpec {
        node_selector: Some(BTreeMap::from([(
            "kubernetes.io/hostname".to_string(),
            "node-a".to_string(),
        )])),
        affinity: Some(Default::default()),
        tolerations: Some(Vec::new()),
        ..Default::default()
    };
    assert_eq!(
        central_recipe_tolerations_refusal(Some(&narrowing), "x", "kopiur"),
        None
    );
    assert_eq!(
        central_recipe_tolerations_refusal(None, "x", "kopiur"),
        None
    );
    assert_eq!(
        central_recipe_tolerations_refusal(Some(&MoverSpec::default()), "x", "kopiur"),
        None
    );
}
