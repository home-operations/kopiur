//! The spec-level CEL rules about how a repository is reached, run through a CEL
//! interpreter. The API server's own evaluator is only covered by the kind tests.

use cel::{Context, Program, Value};
use kube::CustomResourceExt;
use serde_json::json;

use crate::{ClusterRepository, Repository};

/// `(rule, message)` of every spec rule of a CRD.
fn spec_rules(crd: impl serde::Serialize) -> Vec<(String, String)> {
    let json = serde_json::to_value(crd).unwrap();
    json["spec"]["versions"][0]["schema"]["openAPIV3Schema"]["properties"]["spec"]
        ["x-kubernetes-validations"]
        .as_array()
        .expect("spec rules")
        .iter()
        .map(|r| {
            let text = |key: &str| r[key].as_str().unwrap().to_string();
            (text("rule"), text("message"))
        })
        .collect()
}

/// The messages of the rules that fail. As in the API server, a rule naming
/// `oldSelf` runs only on UPDATE, and a rule that errors counts as failing.
fn failures(
    rules: &[(String, String)],
    old: Option<&serde_json::Value>,
    new: &serde_json::Value,
) -> Vec<String> {
    let mut ctx = Context::default();
    ctx.add_variable("self", new).unwrap();
    if let Some(old) = old {
        ctx.add_variable("oldSelf", old).unwrap();
    }
    rules
        .iter()
        .filter(|(rule, _)| old.is_some() || !rule.contains("oldSelf"))
        .filter(|(rule, _)| {
            let result = Program::compile(rule).expect("rule compiles").execute(&ctx);
            !matches!(result, Ok(Value::Bool(true)))
        })
        .map(|(_, message)| message.clone())
        .collect()
}

#[test]
fn the_cel_rules_hold_on_both_kinds() {
    let enc = json!({ "passwordSecretRef": { "name": "pw" } });
    let direct = json!({ "backend": { "s3": { "bucket": "b" } }, "encryption": enc });
    let bare = json!({ "backend": { "s3": { "bucket": "b" } } });
    let server = json!({ "backend": { "kopiaServer": { "url": "https://kopia" } } });
    // As stored before `kopiaServer` existed, with every optional block absent.
    let stored = json!({ "backend": { "filesystem": { "path": "/repo" } }, "encryption": enc });
    let created = json!({ "backend": { "filesystem": { "path": "/repo" } }, "encryption": enc,
        "create": { "enabled": true } });

    let repository = spec_rules(Repository::crd());
    let cluster = spec_rules(ClusterRepository::crd());
    assert_eq!(repository, cluster, "the two kinds carry the same rules");

    for (old, new) in [
        (None, &direct),
        (None, &server),
        (Some(&direct), &direct),
        (Some(&server), &server),
        (Some(&stored), &stored),
        (Some(&stored), &created),
        (Some(&stored), &direct),
        (Some(&created), &created),
    ] {
        let failed = failures(&repository, old, new);
        assert_eq!(failed, Vec::<String>::new(), "{old:?} -> {new}");
    }

    let required = "spec.encryption.passwordSecretRef is required";
    let switched = "spec.backend cannot change between direct storage and kopiaServer";
    for (old, new, want) in [
        (None, &bare, required),
        (Some(&direct), &bare, required),
        (Some(&direct), &server, switched),
        (Some(&server), &direct, switched),
    ] {
        let failed = failures(&repository, old, new);
        assert_eq!(failed.len(), 1, "{old:?} -> {new}: {failed:?}");
        assert!(failed[0].starts_with(want), "{failed:?}");
    }
}

#[test]
fn encryption_is_optional_in_both_schemas() {
    for crd in [
        serde_json::to_value(Repository::crd()).unwrap(),
        serde_json::to_value(ClusterRepository::crd()).unwrap(),
    ] {
        let spec = &crd["spec"]["versions"][0]["schema"]["openAPIV3Schema"]["properties"]["spec"];
        let required = spec["required"].as_array().unwrap();
        assert!(required.contains(&json!("backend")), "{required:?}");
        assert!(!required.contains(&json!("encryption")), "{required:?}");
        let server = &spec["properties"]["backend"]["properties"]["kopiaServer"];
        assert_eq!(server["required"], json!(["login", "url"]), "{server}");
    }
}
