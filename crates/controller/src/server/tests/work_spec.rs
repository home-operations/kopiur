use super::*;

#[test]
fn work_spec_maps_password_auth_and_port() {
    let ws = build_server_work_spec(&inputs("ns", gen_auth()));
    assert_eq!(ws.listen_port, 51515);
    assert_eq!(
        ws.auth,
        ServerAuthSpec::Password {
            username: "kopia".into()
        }
    );
    assert_eq!(ws.to_start_spec().address, "0.0.0.0:51515");
}

#[test]
fn work_spec_maps_no_auth() {
    let ws = build_server_work_spec(&inputs("ns", ResolvedAuth::None));
    assert_eq!(ws.auth, ServerAuthSpec::None {});
}

#[test]
fn work_spec_maps_read_only() {
    // Default fixture is read-write; the work spec must not connect read-only.
    let rw = build_server_work_spec(&inputs("ns", gen_auth()));
    assert!(!rw.read_only);
    // Flip the resolved flag → the mover connects read-only.
    let mut ro_inputs = inputs("ns", gen_auth());
    ro_inputs.read_only = true;
    assert!(build_server_work_spec(&ro_inputs).read_only);
}

#[test]
fn status_json_emits_effective_read_only() {
    let pin = ServerStatusPin {
        endpoint: "nas-kopia-ui.ns.svc:51515".into(),
        namespace: "ns".into(),
        auth_mode: "Generate".into(),
        read_only: true,
        generated_secret_ref: Some("nas-kopia-ui-auth".into()),
    };
    let v = server_status_json(&ServerOutcome::Active(pin)).unwrap();
    assert_eq!(v["server"]["readOnly"], serde_json::json!(true));
}

#[test]
fn generated_secret_holds_credentials_once() {
    let s = build_generated_secret(&inputs("ns", gen_auth()), "kopia", "s3cret");
    let data = s.string_data.unwrap();
    assert_eq!(data["username"], "kopia");
    assert_eq!(data["password"], "s3cret");
    assert_eq!(s.metadata.name.as_deref(), Some("nas-kopia-ui-auth"));
}

#[test]
fn config_map_round_trips_the_work_spec() {
    let cm = build_server_config_map(&inputs("ns", gen_auth())).unwrap();
    let body = &cm.data.unwrap()[SERVER_SPEC_FILE];
    let parsed: ServerWorkSpec = serde_json::from_str(body).unwrap();
    assert_eq!(parsed.listen_port, 51515);
}
