use super::*;
use crate::ClusterRepository;
use crate::backend::{Backend, KopiaServerBackend};
use crate::creds::RepositoryCredentials;
use crate::error::KopiaServerError;
use crate::repository::{AnyRepository, Repository};
use crate::testutil::from_yaml;

fn encryption() -> Encryption {
    from_yaml("passwordSecretRef: { name: pw }")
}

fn server_backend(mode: &str) -> KopiaServerBackend {
    from_yaml(&format!(
        "{{ url: \"https://Kopia:51515/\", login: {{ username: kopiur, hostname: cluster-a, \
         passwordSecretRef: {{ name: login, key: password }} }}, snapshotIdentity: {mode} }}"
    ))
}

#[test]
fn both_repository_kinds_route_direct() {
    let object = |kind: &str, extra: &str| {
        format!(
            "{{ apiVersion: kopiur.home-operations.com/v1alpha1, kind: {kind}, \
             metadata: {{ name: r, namespace: media }}, spec: {{ backend: {{ s3: {{ bucket: b }} }}, \
             encryption: {{ passwordSecretRef: {{ name: pw, namespace: media }} }}{extra} }} }}"
        )
    };
    let repo: Repository = from_yaml(&object("Repository", ""));
    let cluster: ClusterRepository = from_yaml(&object(
        "ClusterRepository",
        ", allowedNamespaces: { all: true }",
    ));
    for any in [AnyRepository::from(&repo), AnyRepository::from(&cluster)] {
        let route = any.route().unwrap();
        let RepositoryRoute::Direct(access) = &route else {
            panic!("expected a direct route, got {route:?}")
        };
        assert_eq!(Backend::from(access.backend().clone()), *any.spec_backend());
        assert_eq!(Some(access.encryption()), any.encryption());
        assert_eq!(OtherWriters::for_route(&route), OtherWriters::None);
        assert_eq!(
            CatalogVisibility::for_route(&route),
            CatalogVisibility::Full
        );
        assert_eq!(any.observed_id(), None);
    }
}

#[test]
fn observed_id_reads_the_status_pin() {
    let mut repo: Repository = from_yaml(
        "{ apiVersion: kopiur.home-operations.com/v1alpha1, kind: Repository, \
         metadata: { name: r, namespace: media }, spec: { backend: { s3: { bucket: b } }, \
         encryption: { passwordSecretRef: { name: pw } } }, status: { uniqueId: \"\" } }",
    );
    assert_eq!(AnyRepository::from(&repo).observed_id(), None);
    repo.status.as_mut().unwrap().unique_id = Some("9f3a".into());
    assert_eq!(
        AnyRepository::from(&repo).observed_id(),
        crate::repository::ObservedRepositoryId::parse("9f3a")
    );
}

#[test]
fn a_direct_backend_without_encryption_is_an_error_not_a_server() {
    let backend: Backend = from_yaml("s3: { bucket: b }");
    let err = RepositoryRoute::resolve(backend.split(), None).unwrap_err();
    assert_eq!(err, RouteError::MissingEncryption { backend: "S3" });
    let msg = err.to_string();
    assert_eq!(crate::message_shape_issue(&msg), None, "{msg}");
    assert!(msg.contains("spec.encryption.passwordSecretRef"), "{msg}");
}

#[test]
fn a_server_resolves_to_parsed_values() {
    for (mode, want) in [
        ("PerPolicy", SnapshotIdentityMode::PerPolicy),
        ("Login", SnapshotIdentityMode::Login),
    ] {
        let wire = server_backend(mode);
        let route = RepositoryRoute::resolve(BackendRef::Server(&wire), None).unwrap();
        assert_eq!(OtherWriters::for_route(&route), OtherWriters::Possible);
        assert_eq!(
            CatalogVisibility::for_route(&route),
            CatalogVisibility::AclScoped
        );
        let RepositoryRoute::Server(access) = &route else {
            panic!("expected a server route")
        };
        assert_eq!(access.url().as_str(), "https://kopia:51515");
        assert_eq!(access.trust(), &TrustAnchor::SystemRoots);
        assert_eq!(access.login().to_string(), "kopiur@cluster-a");
        assert_eq!(access.password_secret_ref().name, "login");
        assert_eq!(access.snapshot_identity(), want);
    }
}

#[test]
fn a_malformed_server_is_an_error() {
    let mut wire = server_backend("Login");
    wire.url = "http://kopia".into();
    assert!(matches!(
        RepositoryRoute::resolve(BackendRef::Server(&wire), Some(&encryption())),
        Err(RouteError::KopiaServer(
            KopiaServerError::UrlNotHttps { .. }
        ))
    ));
}

#[test]
fn a_blank_login_secret_is_refused() {
    for (name, key, field) in [
        ("", None, "name"),
        (" ", None, "name"),
        ("login", Some(""), "key"),
        ("login", Some(" "), "key"),
    ] {
        let mut wire = server_backend("Login");
        wire.login.password_secret_ref.name = name.into();
        wire.login.password_secret_ref.key = key.map(str::to_string);
        assert_eq!(
            ServerAccess::parse(&wire),
            Err(KopiaServerError::BlankPasswordSecret { field }),
            "{name:?} {key:?}"
        );
    }
    let mut wire = server_backend("Login");
    wire.login.password_secret_ref.key = None;
    assert!(
        ServerAccess::parse(&wire).is_ok(),
        "an absent key has a default"
    );
}

#[test]
fn each_route_carries_its_own_kind_of_credentials() {
    let s3: Backend = from_yaml("s3: { bucket: b, auth: { secretRef: { name: keys } } }");
    let direct = RepositoryRoute::resolve(s3.split(), Some(&encryption())).unwrap();
    match direct.credentials() {
        RepositoryCredentials::EncryptionPassword { password, storage } => {
            assert_eq!(password.name, "pw");
            assert_eq!(storage.map(|s| s.name.as_str()), Some("keys"));
        }
        other @ RepositoryCredentials::ServerUser { .. } => panic!("{other:?}"),
    }
    let wire = server_backend("PerPolicy");
    let server = RepositoryRoute::resolve(BackendRef::Server(&wire), None).unwrap();
    match server.credentials() {
        RepositoryCredentials::ServerUser { login, password } => {
            assert_eq!(login.username(), "kopiur");
            assert_eq!(password.name, "login");
        }
        other @ RepositoryCredentials::EncryptionPassword { .. } => panic!("{other:?}"),
    }
}
