use super::*;
use crate::testutil::from_yaml;

#[test]
fn generate_auth_is_externally_tagged_empty_object() {
    // The empty-struct variant is a path the rest of the API never exercises;
    // prove it encodes as `{ generate: {} }`, not a bare string.
    let auth: ServerAuth = from_yaml("generate: {}\n");
    assert_eq!(auth.kind_str(), "Generate");
    let v = serde_json::to_value(&auth).unwrap();
    assert!(v.get("generate").is_some(), "wire shape: {v}");
    assert!(v["generate"].is_object());
}

#[test]
fn secret_ref_auth_roundtrips() {
    let auth: ServerAuth =
        from_yaml("secretRef:\n  name: ui\n  usernameKey: username\n  passwordKey: password\n");
    match &auth {
        ServerAuth::SecretRef(s) => {
            assert_eq!(s.name, "ui");
            assert_eq!(s.username_key, "username");
            assert_eq!(s.password_key, "password");
        }
        other => panic!("expected SecretRef, got {}", other.kind_str()),
    }
    let reparsed: ServerAuth =
        serde_json::from_value(serde_json::to_value(&auth).unwrap()).unwrap();
    assert_eq!(auth, reparsed);
}

#[test]
fn insecure_auth_carries_acknowledgement() {
    let auth: ServerAuth = from_yaml("insecure:\n  acknowledgeInsecure: true\n");
    match &auth {
        ServerAuth::Insecure(i) => assert!(i.acknowledge_insecure),
        other => panic!("expected Insecure, got {}", other.kind_str()),
    }
    // Default (no ack) is the un-acknowledged state.
    let auth2: ServerAuth = from_yaml("insecure: {}\n");
    assert!(matches!(auth2, ServerAuth::Insecure(i) if !i.acknowledge_insecure));
}

#[test]
fn unknown_auth_variant_is_rejected() {
    let value: serde_json::Value = serde_saphyr::from_str("oauth: {}\n").unwrap();
    assert!(serde_json::from_value::<ServerAuth>(value).is_err());
}

#[test]
fn service_type_serializes_with_exact_k8s_casing() {
    // The regression guard: `rename_all = camelCase` here would emit `clusterIp`.
    assert_eq!(
        serde_json::to_value(ServiceType::ClusterIP).unwrap(),
        serde_json::json!("ClusterIP")
    );
    assert_eq!(
        serde_json::to_value(ServiceType::NodePort).unwrap(),
        serde_json::json!("NodePort")
    );
    assert_eq!(
        serde_json::to_value(ServiceType::LoadBalancer).unwrap(),
        serde_json::json!("LoadBalancer")
    );
    let t: ServiceType = serde_json::from_value(serde_json::json!("LoadBalancer")).unwrap();
    assert_eq!(t, ServiceType::LoadBalancer);
}

#[test]
fn service_defaults_type_clusterip_and_resolves_default_port() {
    let svc = ServerService::default();
    assert_eq!(svc.r#type, ServiceType::ClusterIP);
    assert_eq!(svc.resolved_port(), DEFAULT_SERVER_PORT);
    assert_eq!(
        ServerService {
            port: Some(8080),
            ..Default::default()
        }
        .resolved_port(),
        8080
    );
}

#[test]
fn read_only_defaults_off_and_roundtrips() {
    // Omitted ⇒ None (the controller resolves the effective value).
    let off: ServerSpec = from_yaml("auth:\n  generate: {}\n");
    assert_eq!(off.read_only, None);
    // Present ⇒ pinned bool, externally visible as `readOnly`.
    let on: ServerSpec = from_yaml("readOnly: true\nauth:\n  generate: {}\n");
    assert_eq!(on.read_only, Some(true));
    let v = serde_json::to_value(&on).unwrap();
    assert_eq!(v["readOnly"], serde_json::json!(true));
    let reparsed: ServerSpec = serde_json::from_value(v).unwrap();
    assert_eq!(on, reparsed);
    // Default ServerSpec leaves it unset (so an unconfigured server is unaffected).
    assert_eq!(ServerSpec::default().read_only, None);
}

#[test]
fn status_pins_effective_read_only() {
    let st: ServerStatus = from_yaml("readOnly: true\nauthMode: Generate\n");
    assert_eq!(st.read_only, Some(true));
    let v = serde_json::to_value(&st).unwrap();
    assert_eq!(v["readOnly"], serde_json::json!(true));
}

#[test]
fn server_spec_carries_pod_security_context_supplemental_groups() {
    // The NFS-shared-group knob: a supplemental GID the server joins so it can
    // write a group-owned export (fsGroup being a no-op on NFS).
    let spec: ServerSpec =
        from_yaml("auth:\n  generate: {}\npodSecurityContext:\n  supplementalGroups: [3001]\n");
    let psc = spec
        .pod_security_context
        .as_ref()
        .expect("podSecurityContext present");
    assert_eq!(psc.supplemental_groups.as_deref(), Some(&[3001i64][..]));
    // Structurally stable through the cluster's YAML→JSON→typed→JSON path.
    let reparsed: ServerSpec =
        serde_json::from_value(serde_json::to_value(&spec).unwrap()).unwrap();
    assert_eq!(spec, reparsed);
    // Absent by default (skip_serializing_if) so the wire shape stays minimal.
    let bare: ServerSpec = from_yaml("auth:\n  generate: {}\n");
    assert!(bare.pod_security_context.is_none());
    assert!(
        serde_json::to_value(&bare)
            .unwrap()
            .get("podSecurityContext")
            .is_none()
    );
}

#[test]
fn cluster_server_spec_flattens_pod_security_context() {
    let cs: ClusterServerSpec = from_yaml(
        "namespace: kopiur-system\npodSecurityContext:\n  supplementalGroups: [3001]\n  fsGroup: 3001\n",
    );
    assert_eq!(cs.namespace, "kopiur-system");
    let psc = cs.server.pod_security_context.as_ref().unwrap();
    assert_eq!(psc.supplemental_groups.as_deref(), Some(&[3001i64][..]));
    assert_eq!(psc.fs_group, Some(3001));
}

#[test]
fn cluster_server_spec_flattens_namespace_with_base() {
    let cs: ClusterServerSpec = from_yaml(
        "namespace: kopiur-system\nauth:\n  generate: {}\nservice:\n  type: NodePort\n  port: 30515\n",
    );
    assert_eq!(cs.namespace, "kopiur-system");
    assert_eq!(cs.server.auth.as_ref().unwrap().kind_str(), "Generate");
    let svc = cs.server.service.as_ref().unwrap();
    assert_eq!(svc.r#type, ServiceType::NodePort);
    assert_eq!(svc.resolved_port(), 30515);
    // Flattened round-trip is structurally stable.
    let reparsed: ClusterServerSpec =
        serde_json::from_value(serde_json::to_value(&cs).unwrap()).unwrap();
    assert_eq!(cs, reparsed);
}
