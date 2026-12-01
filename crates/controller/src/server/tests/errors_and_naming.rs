use super::*;

fn api_error(code: u16) -> crate::error::Error {
    use kube::core::Status;
    crate::error::Error::Kube(kube::Error::Api(Box::new(Status {
        code,
        message: "boom".into(),
        reason: "Forbidden".into(),
        ..Default::default()
    })))
}

#[test]
fn server_secret_403_maps_to_rbac_toggle_hint() {
    let mapped = map_server_secret_error(api_error(403), "nas-kopia-ui-auth", "backups");
    match mapped {
        crate::error::Error::MissingDependency(m) => {
            assert!(m.contains("HTTP 403"), "message: {m}");
            assert!(m.contains("features.kopiaUi.enabled: true"), "message: {m}");
            assert!(m.contains("`nas-kopia-ui-auth`"), "message: {m}");
            assert!(m.contains("`backups`"), "message: {m}");
        }
        other => panic!("expected MissingDependency, got {other:?}"),
    }
}

#[test]
fn server_secret_non_403_passes_through_unchanged() {
    assert!(matches!(
        map_server_secret_error(api_error(500), "nas-kopia-ui-auth", "backups"),
        crate::error::Error::Kube(_)
    ));
}

#[test]
fn object_names_are_derived_from_instance() {
    assert_eq!(server_object_name("nas"), "nas-kopia-ui");
    assert_eq!(generated_secret_name("nas"), "nas-kopia-ui-auth");
}
