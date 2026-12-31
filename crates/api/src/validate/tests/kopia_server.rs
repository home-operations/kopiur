use std::collections::BTreeMap;

use super::*;
use crate::backend::Backend;
use crate::consts::ALLOW_SERVER_URL_CHANGE_ANNOTATION;
use crate::error::{RouteError, ServerAccessError, StorageOnlyConsumer, StorageOnlyField};
use crate::repository::{AnyRepository, Repository};
use crate::testutil::from_yaml;
use crate::{ClusterRepository, message_shape_issue};

const SERVER: &str = "backend: { kopiaServer: { url: \"https://kopia:51515\", login: \
     { username: kopiur, hostname: cluster-a, passwordSecretRef: { name: login } } } }\n";
const DIRECT: &str = "backend: { s3: { bucket: b } }\n";
const ENCRYPTION: &str = "encryption: { passwordSecretRef: { name: pw } }\n";
const LOGIN_MODE: &str = "backend: { kopiaServer: { url: \"https://kopia:51515\", login: \
     { username: kopiur, hostname: cluster-a, passwordSecretRef: { name: login } }, \
     snapshotIdentity: Login } }\n";

fn server_block(fields: &str) -> Backend {
    from_yaml(&format!(
        "kopiaServer: {{ url: \"https://kopia:51515\", login: {{ username: kopiur, \
         hostname: cluster-a, passwordSecretRef: {{ name: login }} }}, {fields} }}"
    ))
}

/// `body` as a `Repository` and as a `ClusterRepository`, through admission's
/// aggregate for each.
fn admitted(body: &str) -> [Vec<ValidationError>; 2] {
    [
        validate_repository(&from_yaml(body)),
        validate_cluster_repository(&from_yaml(&format!(
            "{body}allowedNamespaces: {{ all: true }}\n"
        ))),
    ]
}

/// `body` through the check the reconcilers run, for both kinds. `unique_id` is
/// the stored `status.uniqueId`.
fn reconciled(body: &str, unique_id: Option<&str>) -> [Vec<ValidationError>; 2] {
    let mut repo = Repository::new("r", from_yaml(body));
    let mut cluster = ClusterRepository::new(
        "r",
        from_yaml(&format!("{body}allowedNamespaces: {{ all: true }}\n")),
    );
    if let Some(id) = unique_id {
        repo.status.get_or_insert_default().unique_id = Some(id.into());
        cluster.status.get_or_insert_default().unique_id = Some(id.into());
    }
    [
        validate_repository_access(AnyRepository::from(&repo)),
        validate_repository_access(AnyRepository::from(&cluster)),
    ]
}

/// What a user writes for each field, and a value of it that must stay legal.
fn field_yaml(field: StorageOnlyField) -> &'static str {
    match field {
        StorageOnlyField::Encryption => ENCRYPTION,
        StorageOnlyField::Create => "create: { enabled: false }\n",
        StorageOnlyField::Seed => "seed: { from: { backend: { s3: { bucket: mirror } } } }\n",
        StorageOnlyField::Parameters => "parameters: {}\n",
        StorageOnlyField::Maintenance => "maintenance: { enabled: true }\n",
        StorageOnlyField::Throttle => {
            "moverDefaults: { throttle: { uploadBytesPerSecond: 1000 } }\n"
        }
        StorageOnlyField::IndexBlobWarnThreshold => "health: { indexBlobWarnThreshold: 500 }\n",
        StorageOnlyField::Server => "server: { namespace: kopia }\n",
    }
}

fn assert_well_formed(e: &ValidationError) {
    let msg = e.to_string();
    assert_eq!(message_shape_issue(&msg), None, "{msg}");
    assert!(msg.contains("Fix: "), "{msg}");
    assert!(msg.contains("spec."), "names no full field path: {msg}");
}

#[test]
fn a_minimal_server_repository_is_accepted() {
    for body in [SERVER, LOGIN_MODE] {
        assert_eq!(admitted(body), [vec![], vec![]]);
        assert_eq!(reconciled(body, None), [vec![], vec![]]);
    }
}

#[test]
fn every_storage_only_field_is_refused_on_a_server() {
    for field in StorageOnlyField::ALL {
        let body = format!("{SERVER}{}", field_yaml(field));
        let want: ValidationError = ServerAccessError::FieldNeedsStorage { field }.into();
        assert_well_formed(&want);
        assert!(want.to_string().starts_with(field.path()), "{want}");
        // Exactly one error: no rule about the inside of a refused block.
        assert_eq!(admitted(&body), [vec![want.clone()], vec![want.clone()]]);
        assert_eq!(reconciled(&body, None), [vec![want.clone()], vec![want]]);
    }
}

#[test]
fn every_storage_only_field_still_works_on_direct_storage() {
    for field in StorageOnlyField::ALL {
        let body = match field {
            StorageOnlyField::Encryption => format!("{DIRECT}{ENCRYPTION}"),
            StorageOnlyField::Create
            | StorageOnlyField::Seed
            | StorageOnlyField::Parameters
            | StorageOnlyField::Maintenance
            | StorageOnlyField::Throttle
            | StorageOnlyField::IndexBlobWarnThreshold
            | StorageOnlyField::Server => format!("{DIRECT}{ENCRYPTION}{}", field_yaml(field)),
        };
        assert_eq!(admitted(&body), [vec![], vec![]], "{field}");
        assert_eq!(reconciled(&body, None), [vec![], vec![]], "{field}");
    }
}

#[test]
fn every_refused_field_is_reported_at_once() {
    let all: String = StorageOnlyField::ALL.map(field_yaml).concat();
    // `health` and `moverDefaults` are separate keys, so the blocks concatenate.
    for errs in admitted(&format!("{SERVER}{all}")) {
        assert_eq!(errs.len(), StorageOnlyField::ALL.len(), "{errs:?}");
    }
}

#[test]
fn settings_that_mean_off_or_are_filled_in_by_the_api_server_are_accepted() {
    for extra in [
        "maintenance: { enabled: false }\n",
        "health: { indexBlobWarnThreshold: 0 }\n",
        // What the API server stores for `health: { probe: {} }`: it fills in the
        // schema default, so the default cannot be told apart from an absent field.
        "health: { indexBlobWarnThreshold: 1000, probe: { interval: 5m } }\n",
        "moverDefaults: { ttlSecondsAfterFinished: 60 }\n",
        "mode: ReadOnly\n",
        "suspend: true\n",
        "bootstrap: { failurePolicy: { activeDeadlineSeconds: 300 } }\n",
    ] {
        let body = format!("{SERVER}{extra}");
        assert_eq!(admitted(&body), [vec![], vec![]], "{extra}");
        assert_eq!(reconciled(&body, None), [vec![], vec![]], "{extra}");
    }
}

#[test]
fn direct_storage_without_encryption_is_refused() {
    let want: ValidationError = RouteError::MissingEncryption { backend: "S3" }.into();
    assert_well_formed(&want);
    assert_eq!(admitted(DIRECT), [vec![want.clone()], vec![want.clone()]]);
    assert_eq!(reconciled(DIRECT, None), [vec![want.clone()], vec![want]]);
}

#[test]
fn malformed_server_values_are_refused() {
    for (block, needle) in [
        (
            "url: \"http://kopia:51515\", login: { username: u, hostname: h, passwordSecretRef: { name: l } }",
            "url uses http",
        ),
        (
            "url: \"https://kopia/path\", login: { username: u, hostname: h, passwordSecretRef: { name: l } }",
            "a path",
        ),
        (
            "url: \"https://kopia\", login: { username: U, hostname: h, passwordSecretRef: { name: l } }",
            "login.username",
        ),
        (
            "url: \"https://kopia\", login: { username: u, hostname: h, passwordSecretRef: { name: \"\" } }",
            "passwordSecretRef.name",
        ),
        (
            "url: \"https://kopia\", trust: { fingerprint: { sha256: abc } }, login: { username: u, hostname: h, passwordSecretRef: { name: l } }",
            "trust.fingerprint.sha256",
        ),
        (
            "url: \"https://kopia\", trust: { caBundle: { name: \"\" } }, login: { username: u, hostname: h, passwordSecretRef: { name: l } }",
            "trust.caBundle.name",
        ),
    ] {
        let body = format!("backend: {{ kopiaServer: {{ {block} }} }}\n");
        for errs in admitted(&body).into_iter().chain(reconciled(&body, None)) {
            let [e] = errs.as_slice() else {
                panic!("{needle}: {errs:?}")
            };
            assert!(
                matches!(e, ValidationError::Route(RouteError::KopiaServer(_))),
                "{e:?}"
            );
            assert!(e.to_string().contains(needle), "{needle}: {e}");
            assert_well_formed(e);
        }
    }
}

#[test]
fn an_update_cannot_move_between_storage_and_a_server() {
    let direct = format!("{DIRECT}{ENCRYPTION}");
    let other_direct = format!("backend: {{ filesystem: {{ path: /repo }} }}\n{ENCRYPTION}");
    let both = |old: &str, new: &str| {
        let cluster =
            |body: &str| from_yaml(&format!("{body}allowedNamespaces: {{ all: true }}\n"));
        [
            validate_repository_immutability(&from_yaml(old), &from_yaml(new)),
            validate_cluster_repository_immutability(&cluster(old), &cluster(new)),
        ]
    };
    for (old, new, from, to) in [
        (direct.as_str(), SERVER, "S3", "KopiaServer"),
        (SERVER, direct.as_str(), "KopiaServer", "S3"),
    ] {
        let want: ValidationError = ServerAccessError::AccessKindChanged { from, to }.into();
        assert_well_formed(&want);
        assert_eq!(both(old, new), [vec![want.clone()], vec![want]]);
    }
    for (old, new) in [
        (SERVER, LOGIN_MODE),
        (SERVER, SERVER),
        (direct.as_str(), other_direct.as_str()),
    ] {
        assert_eq!(both(old, new), [vec![], vec![]], "{old} -> {new}");
    }
}

#[test]
fn a_pin_of_the_other_kind_stops_the_reconcilers() {
    let direct = format!("{DIRECT}{ENCRYPTION}");
    for (body, pin) in [
        (SERVER, "9f3a"),
        (direct.as_str(), "kopia-server:https://kopia:51515"),
        // A damaged server pin is still a server pin.
        (direct.as_str(), "kopia-server:"),
    ] {
        for errs in reconciled(body, Some(pin)) {
            let [e] = errs.as_slice() else {
                panic!("{pin}: {errs:?}")
            };
            assert!(
                matches!(
                    e,
                    ValidationError::ServerAccess(ServerAccessError::PinMismatch { .. })
                ),
                "{e:?}"
            );
            assert!(e.to_string().contains(pin), "{e}");
            assert_well_formed(e);
        }
    }
    for (body, pin) in [
        (direct.as_str(), "9f3a"),
        (direct.as_str(), ""),
        (SERVER, "kopia-server:https://kopia:51515"),
        (SERVER, "kopia-server:"),
        (SERVER, ""),
    ] {
        assert_eq!(reconciled(body, Some(pin)), [vec![], vec![]], "{pin}");
    }
}

#[test]
fn a_new_url_needs_an_acknowledgement_naming_it() {
    let at = |url: &str| -> Backend {
        from_yaml(&format!(
            "kopiaServer: {{ url: \"{url}\", login: {{ username: u, hostname: h, \
             passwordSecretRef: {{ name: l }} }} }}"
        ))
    };
    let (old, new) = (at("https://old:51515"), at("https://new:51515"));
    let pin = Some("kopia-server:https://old:51515");
    let ack = |value: &str| {
        BTreeMap::from([(
            ALLOW_SERVER_URL_CHANGE_ANNOTATION.to_string(),
            value.to_string(),
        )])
    };
    let refused: ValidationError = ServerAccessError::UrlChangeNotAcknowledged {
        url: "https://new:51515".into(),
    }
    .into();
    assert_well_formed(&refused);
    assert!(
        refused
            .to_string()
            .contains("kopiur.home-operations.com/allow-server-url-change: https://new:51515"),
        "{refused}"
    );

    for annotations in [
        None,
        Some(ack("true")),
        Some(ack("https://old:51515")),
        Some(ack("")),
    ] {
        assert_eq!(
            validate_server_url_change(&old, &new, pin, annotations.as_ref()),
            Err(refused.clone()),
            "{annotations:?}"
        );
    }
    // A pin nobody can read still means the repository was in use.
    for pin in ["kopia-server:", "9f3a"] {
        assert_eq!(
            validate_server_url_change(&old, &new, Some(pin), None),
            Err(refused.clone())
        );
    }
    for value in ["https://new:51515", "https://NEW:51515/"] {
        let ok = validate_server_url_change(&old, &new, pin, Some(&ack(value)));
        assert_eq!(ok, Ok(()), "{value}");
    }
}

#[test]
fn a_url_edit_that_changes_no_repository_needs_no_acknowledgement() {
    let at = |url: &str| -> Backend {
        from_yaml(&format!(
            "kopiaServer: {{ url: \"{url}\", login: {{ username: u, hostname: h, \
             passwordSecretRef: {{ name: l }} }} }}"
        ))
    };
    let pin = Some("kopia-server:https://a:443");
    let s3: Backend = from_yaml("s3: { bucket: b }");
    let other: Backend = from_yaml("s3: { bucket: c }");
    for (why, old, new, pin) in [
        (
            "another spelling",
            at("https://a"),
            at("https://A:443/"),
            pin,
        ),
        ("never connected", at("https://a"), at("https://b"), None),
        (
            "never connected",
            at("https://a"),
            at("https://b"),
            Some(""),
        ),
        (
            "back to the pinned URL",
            at("https://b"),
            at("https://a"),
            pin,
        ),
        (
            "the URL itself is untouched",
            at("https://b"),
            at("https://b"),
            pin,
        ),
        (
            "an unreadable URL, untouched",
            at("http://b"),
            at("http://b"),
            pin,
        ),
        (
            "refused by validate_backend",
            at("https://a"),
            at("http://b"),
            pin,
        ),
        ("not a server", s3, other, Some("9f3a")),
    ] {
        assert_eq!(
            validate_server_url_change(&old, &new, pin, None),
            Ok(()),
            "{why}"
        );
    }
}

#[test]
fn consumers_that_need_the_storage_refuse_a_server() {
    let refs: [RepositoryRef; 2] = [
        from_yaml("{ name: nas, namespace: media }"),
        from_yaml("{ kind: ClusterRepository, name: nas }"),
    ];
    for consumer in StorageOnlyConsumer::ALL {
        for (reference, label) in refs
            .iter()
            .zip(["Repository media/nas", "ClusterRepository nas"])
        {
            let err = validate_storage_consumer(
                consumer,
                reference,
                &server_block("trust: { systemRoots: {} }"),
            )
            .unwrap_err();
            assert_eq!(
                err,
                ServerAccessError::ConsumerNeedsStorage {
                    consumer,
                    repository: label.into()
                }
                .into()
            );
            assert!(err.to_string().starts_with(consumer.field()), "{err}");
            assert_well_formed(&err);
            let s3: Backend = from_yaml("s3: { bucket: b }");
            assert_eq!(validate_storage_consumer(consumer, reference, &s3), Ok(()));
        }
    }
}

#[test]
fn login_mode_refuses_a_limit_stored_on_the_shared_identity() {
    let policy = |upload: &str| -> SnapshotPolicySpec {
        from_yaml(&format!(
            "repository: {{ name: nas }}\nsources: [ {{ pvc: {{ name: data }} }} ]\n{upload}"
        ))
    };
    let limited = policy("upload: { maxParallelSnapshots: 2 }\n");
    let login = server_block("snapshotIdentity: Login");
    let per_policy = server_block("snapshotIdentity: PerPolicy");
    let s3: Backend = from_yaml("s3: { bucket: b }");
    for reference in [
        from_yaml::<RepositoryRef>("{ name: nas }"),
        from_yaml("{ kind: ClusterRepository, name: nas }"),
    ] {
        let err = validate_policy_for_repository(&limited, &reference, &login).unwrap_err();
        assert!(
            matches!(
                err,
                ValidationError::ServerAccess(ServerAccessError::SharedIdentityLimit { .. })
            ),
            "{err:?}"
        );
        assert_well_formed(&err);
        for (spec, backend) in [
            (&limited, &per_policy),
            (&limited, &s3),
            (&policy("upload: { maxParallelFileReads: 4 }\n"), &login),
            (&policy(""), &login),
        ] {
            assert_eq!(
                validate_policy_for_repository(spec, &reference, backend),
                Ok(())
            );
        }
    }
}

#[test]
fn two_repositories_on_one_server_are_one_target() {
    let at = |url: &str| -> Backend {
        from_yaml(&format!(
            "kopiaServer: {{ url: \"{url}\", login: {{ username: u, hostname: h, \
             passwordSecretRef: {{ name: l }} }} }}"
        ))
    };
    assert!(!replication_destination_differs(
        &at("https://kopia"),
        &at("https://KOPIA:443/")
    ));
    assert!(replication_destination_differs(
        &at("https://kopia"),
        &at("https://kopia:51515")
    ));
    let dav: Backend = from_yaml("webDav: { url: \"https://kopia:443\" }");
    assert!(replication_destination_differs(&at("https://kopia"), &dav));
}

#[test]
fn an_absent_field_is_off_on_a_server_and_on_for_direct_storage() {
    let resolved = |body: &str| {
        let repo = Repository::new("r", from_yaml(body));
        let cluster = ClusterRepository::new(
            "r",
            from_yaml(&format!("{body}allowedNamespaces: {{ all: true }}\n")),
        );
        [AnyRepository::from(&repo), AnyRepository::from(&cluster)].map(|any| {
            (
                any.create_enabled(),
                any.maintenance_enabled(),
                any.index_blob_warn_threshold(),
            )
        })
    };
    assert_eq!(resolved(SERVER), [(false, false, 0); 2]);
    // Even when a refused field slipped past admission.
    let slipped =
        format!("{SERVER}create: {{ enabled: true }}\nmaintenance: {{ enabled: true }}\n");
    assert_eq!(resolved(&slipped), [(false, false, 0); 2]);
    // A direct repository keeps its maintenance even while its spec is unreadable.
    for body in [DIRECT.to_string(), format!("{DIRECT}{ENCRYPTION}")] {
        assert_eq!(resolved(&body), [(true, true, 1000); 2]);
    }
    let off = format!(
        "{DIRECT}{ENCRYPTION}create: {{ enabled: false }}\nmaintenance: {{ enabled: false }}\n\
         health: {{ indexBlobWarnThreshold: 5 }}\n"
    );
    assert_eq!(resolved(&off), [(false, false, 5); 2]);
}
