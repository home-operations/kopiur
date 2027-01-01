use super::*;

use serde_json::json;

fn repository(name: &str, spec: serde_json::Value) -> kopiur_api::Repository {
    serde_json::from_value(json!({
        "apiVersion": kopiur_api::consts::API_VERSION,
        "kind": "Repository",
        "metadata": { "name": name, "namespace": "media" },
        "spec": spec,
    }))
    .unwrap()
}

fn server(name: &str, mode: &str) -> kopiur_api::Repository {
    repository(
        name,
        json!({ "backend": { "kopiaServer": {
            "url": "https://kopia:51515",
            "login": { "username": "kopiur", "hostname": "home",
                       "passwordSecretRef": { "name": "login" } },
            "snapshotIdentity": mode,
        } } }),
    )
}

fn direct(name: &str) -> kopiur_api::Repository {
    repository(
        name,
        json!({
            "backend": { "s3": { "bucket": "b" } },
            "encryption": { "passwordSecretRef": { "name": "pw" } },
        }),
    )
}

fn reference(name: &str) -> RepositoryRef {
    serde_json::from_value(json!({ "kind": "Repository", "name": name })).unwrap()
}

fn identity(username: &str, hostname: &str, path: &str) -> ResolvedIdentity {
    ResolvedIdentity {
        username: username.into(),
        hostname: hostname.into(),
        source_path: Some(path.into()),
    }
}

fn known() -> LoginRepositories {
    let mut known = LoginRepositories::default();
    for repo in [
        server("login", "Login"),
        server("per-policy", "PerPolicy"),
        direct("s3"),
    ] {
        known.add((&repo).into());
    }
    known
}

#[test]
fn a_snapshot_under_a_login_shows_its_policy_and_keeps_the_recorded_name() {
    let recorded = identity("kopiur", "home", "/billing/pg/pvc/data");
    assert_eq!(
        known().show(Some(&reference("login")), "media", &recorded),
        ShownIdentity {
            identity: "pg@billing:/pvc/data".into(),
            recorded: Some("kopiur@home:/billing/pg/pvc/data".into()),
        }
    );
}

#[test]
fn anything_else_is_shown_as_it_is_recorded() {
    let ours = identity("kopiur", "home", "/billing/pg/pvc/data");
    let foreign = identity("alice", "laptop", "/home/alice/docs");
    let odd = identity("kopiur", "home", "/etc");
    let as_is = |id: &ResolvedIdentity| ShownIdentity {
        identity: identity_string(id),
        recorded: None,
    };
    // The same path means nothing where policies are recorded under their own names.
    for (repository, id) in [
        (Some("s3"), &ours),
        (Some("per-policy"), &ours),
        (Some("unknown"), &ours),
        (None, &ours),
        (Some("login"), &foreign),
        (Some("login"), &odd),
    ] {
        let r = repository.map(reference);
        assert_eq!(
            known().show(r.as_ref(), "media", id),
            as_is(id),
            "{repository:?}"
        );
    }
    // Another namespace's repository of the same name is another repository.
    assert_eq!(
        known().show(Some(&reference("login")), "other", &ours),
        as_is(&ours)
    );
}

#[test]
fn a_policy_learns_the_name_its_snapshots_are_recorded_under() {
    let policy = identity("pg", "billing", "/pvc/data");
    assert_eq!(
        known()
            .recorded_name(&reference("login"), "media", &policy)
            .as_deref(),
        Some("kopiur@home:/billing/pg/pvc/data")
    );
    assert_eq!(
        known().recorded_name(&reference("s3"), "media", &policy),
        None
    );
    // One name per volume: there is no single one to show.
    let many = ResolvedIdentity {
        source_path: None,
        ..policy
    };
    assert_eq!(
        known().recorded_name(&reference("login"), "media", &many),
        None
    );
}

#[test]
fn an_ordinary_listing_looks_nothing_up() {
    let snapshot = |repository: &str, path: &str| -> Snapshot {
        serde_json::from_value(json!({
            "apiVersion": kopiur_api::consts::API_VERSION,
            "kind": "Snapshot",
            "metadata": { "name": "s", "namespace": "media" },
            "spec": {},
            "status": {
                "snapshot": {
                    "kopiaSnapshotID": "k1",
                    "identity": { "username": "u", "hostname": "h", "sourcePath": path },
                },
                "resolved": { "repository": { "kind": "Repository", "name": repository } },
            },
        }))
        .unwrap()
    };
    let ordinary = [snapshot("a", "/pvc/data"), snapshot("b", "/data")];
    assert!(repositories_to_check(&ordinary).is_empty());

    let some = [
        snapshot("a", "/pvc/data"),
        snapshot("b", "/billing/pg/pvc/data"),
        snapshot("b", "/billing/pg/pvc/more"),
    ];
    let wanted = repositories_to_check(&some);
    assert_eq!(
        wanted.keys().collect::<Vec<_>>(),
        ["Repository/media/b"],
        "each repository once"
    );
    assert_eq!(
        wanted["Repository/media/b"].namespace.as_deref(),
        Some("media")
    );
}
