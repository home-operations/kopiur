use super::*;
use crate::error::RepositoryError;

// --- validate_server (spec.server) ---

#[test]
fn server_insecure_without_ack_is_rejected() {
    let server = ServerSpec {
        auth: Some(ServerAuth::Insecure(InsecureAuth {
            acknowledge_insecure: false,
        })),
        ..Default::default()
    };
    assert_eq!(
        validate_server(&server, RepositoryMode::ReadWrite),
        vec![RepositoryError::InsecureServerNotAcknowledged.into()]
    );
}

#[test]
fn server_insecure_with_ack_is_ok() {
    let server = ServerSpec {
        auth: Some(ServerAuth::Insecure(InsecureAuth {
            acknowledge_insecure: true,
        })),
        ..Default::default()
    };
    assert!(validate_server(&server, RepositoryMode::ReadWrite).is_empty());
}

#[test]
fn server_generate_and_default_are_ok() {
    assert!(validate_server(&ServerSpec::default(), RepositoryMode::ReadWrite).is_empty());
    let server = ServerSpec {
        auth: Some(ServerAuth::Generate(Default::default())),
        service: Some(ServerService {
            r#type: ServiceType::NodePort,
            port: Some(30515),
            ..Default::default()
        }),
        ..Default::default()
    };
    assert!(validate_server(&server, RepositoryMode::ReadWrite).is_empty());
}

#[test]
fn server_port_zero_is_rejected() {
    let server = ServerSpec {
        service: Some(ServerService {
            port: Some(0),
            ..Default::default()
        }),
        ..Default::default()
    };
    assert_eq!(
        validate_server(&server, RepositoryMode::ReadWrite),
        vec![RepositoryError::InvalidServerPort { port: 0 }.into()]
    );
}

#[test]
fn server_read_only_false_on_read_only_repo_is_rejected() {
    // Contradictory: a ReadOnly repository cannot serve a writable UI.
    let server = ServerSpec {
        read_only: Some(false),
        ..Default::default()
    };
    let errs = validate_server(&server, RepositoryMode::ReadOnly);
    assert_eq!(errs.len(), 1, "{errs:?}");
    assert!(matches!(
        &errs[0],
        ValidationError::InvalidFieldValue { field, .. } if field == "server.readOnly"
    ));
    // The same field on a ReadWrite repo (the opt-in) is fine, as is omitting it.
    assert!(validate_server(&server, RepositoryMode::ReadWrite).is_empty());
    let on = ServerSpec {
        read_only: Some(true),
        ..Default::default()
    };
    assert!(validate_server(&on, RepositoryMode::ReadOnly).is_empty());
    assert!(validate_server(&ServerSpec::default(), RepositoryMode::ReadOnly).is_empty());
}

#[test]
fn cluster_repository_server_requires_namespace() {
    // A blank `server.namespace` on a ClusterRepository is rejected (cluster-scoped
    // resources have no implicit namespace). Built the cluster's way (YAML → typed)
    // so the test is robust to unrelated spec fields.
    let spec: ClusterRepositorySpec = crate::testutil::from_yaml(
        r#"
backend:
  filesystem:
    path: /r
encryption:
  passwordSecretRef:
    name: s
    namespace: kopia-system
allowedNamespaces:
  all: true
server:
  namespace: "  "
"#,
    );
    let errs = validate_cluster_repository(&spec);
    assert!(errs.contains(&ValidationError::Repository(
        RepositoryError::ServerNamespaceRequired
    )));
}
