use super::*;

fn api_error(code: u16) -> Error {
    Error::Kube(kube::Error::Api(Box::new(Status {
        code,
        message: "boom".into(),
        reason: "Forbidden".into(),
        ..Default::default()
    })))
}

// --- projected_ownership: the stable-name collision guard ----------------

fn secret_owned_by(uid: &str) -> Secret {
    let mut o = owner("other");
    o.uid = uid.into();
    Secret {
        metadata: ObjectMeta {
            name: Some("app-creds-0".into()),
            owner_references: Some(vec![o]),
            ..Default::default()
        },
        ..Default::default()
    }
}

#[test]
fn ownership_free_when_absent() {
    assert!(matches!(
        projected_ownership(None, "uid-123"),
        ProjectedOwnership::Free
    ));
}

#[test]
fn ownership_self_when_controller_uid_matches() {
    let s = secret_owned_by("uid-123");
    assert!(matches!(
        projected_ownership(Some(&s.metadata), "uid-123"),
        ProjectedOwnership::OwnedBySelf
    ));
}

#[test]
fn ownership_other_when_uid_differs_or_controller_ref_missing() {
    let s = secret_owned_by("uid-999");
    assert!(matches!(
        projected_ownership(Some(&s.metadata), "uid-123"),
        ProjectedOwnership::OwnedByOther(Some(_))
    ));
    // A same-named Secret with NO controller ownerRef (e.g. a user-created
    // one) must also fail closed — never overwrite it.
    let bare = Secret {
        metadata: ObjectMeta {
            name: Some("app-creds-0".into()),
            ..Default::default()
        },
        ..Default::default()
    };
    assert!(matches!(
        projected_ownership(Some(&bare.metadata), "uid-123"),
        ProjectedOwnership::OwnedByOther(None)
    ));
}

#[test]
fn name_conflict_message_names_both_owners() {
    let mut other = owner("db");
    other.kind = "Restore".into();
    let msg = projection_name_conflict_message("db-creds-0", "team-a", Some(&other), &ctx());
    // what
    assert!(msg.contains("`db-creds-0`"));
    assert!(msg.contains("`team-a`"));
    // why: who owns it now, and who wanted it
    assert!(msg.contains("Restore `db`"));
    assert!(msg.contains("ClusterRepository `shared`"));
    // fix
    assert!(msg.contains("rename"));

    let unowned = projection_name_conflict_message("db-creds-0", "team-a", None, &ctx());
    assert!(unowned.contains("not managed by kopiur"));
    // Guard the message class against mangled string continuations (a
    // missing `\` embeds the source indentation as literal spaces).
    assert!(
        !msg.contains("  "),
        "message must not embed space runs: {msg}"
    );
    assert!(
        !unowned.contains("  "),
        "message must not embed space runs: {unowned}"
    );
}

// --- is_reapable_projected_copy: shrink/disable cleanup fail-closed gate --

#[test]
fn reapable_requires_marker_label_and_owner_uid() {
    let src = Secret {
        metadata: ObjectMeta {
            name: Some("repo-pw".into()),
            namespace: Some("kopiur-system".into()),
            ..Default::default()
        },
        ..Default::default()
    };
    let ours = build_projected_secret(
        "app-maint-creds-1",
        "team-a",
        owner("app"),
        &src,
        chrono::Utc::now(),
    );
    assert!(is_reapable_projected_copy(&ours.metadata, "uid-123"));
    // Different owner uid: not ours to delete.
    assert!(!is_reapable_projected_copy(&ours.metadata, "uid-999"));
    // No marker label (a legacy per-run copy, or a user Secret): never
    // reaped by the resolve path — the sweep owns the legacy case.
    let mut legacy = ours.clone();
    legacy
        .metadata
        .labels
        .as_mut()
        .unwrap()
        .remove(crate::consts::CREDS_SCOPE_LABEL);
    assert!(!is_reapable_projected_copy(&legacy.metadata, "uid-123"));
}

#[test]
fn projected_secret_copies_data_and_is_owned_and_labeled() {
    let mut src = Secret {
        metadata: ObjectMeta {
            name: Some("repo-pw".into()),
            namespace: Some("kopiur-system".into()),
            ..Default::default()
        },
        ..Default::default()
    };
    src.data = Some(BTreeMap::from([(
        "KOPIA_PASSWORD".to_string(),
        k8s_openapi::ByteString(b"hunter2".to_vec()),
    )]));

    let s = build_projected_secret(
        "job-creds-0",
        "team-a",
        owner("job"),
        &src,
        chrono::Utc::now(),
    );

    assert_eq!(s.metadata.name.as_deref(), Some("job-creds-0"));
    assert_eq!(s.metadata.namespace.as_deref(), Some("team-a"));
    // Owned by the consuming CR in the SAME namespace → valid ownerRef, native GC.
    let owners = s.metadata.owner_references.as_ref().unwrap();
    assert_eq!(owners.len(), 1);
    assert_eq!(owners[0].kind, "Snapshot");
    assert_eq!(owners[0].controller, Some(true));
    // Data copied verbatim; type defaulted to Opaque; not immutable (refreshable).
    assert_eq!(s.data, src.data);
    assert_eq!(s.type_.as_deref(), Some("Opaque"));
    assert_eq!(s.immutable, None);
    // Managed labels + source annotation for discoverability.
    let labels = s.metadata.labels.as_ref().unwrap();
    assert_eq!(
        labels
            .get("app.kubernetes.io/managed-by")
            .map(String::as_str),
        Some("kopiur")
    );
    assert_eq!(
        labels
            .get("app.kubernetes.io/component")
            .map(String::as_str),
        Some("credentials")
    );
    // The scope marker distinguishes stable per-CR copies from legacy
    // per-run ones, which the periodic sweep reaps (#231).
    assert_eq!(
        labels
            .get(crate::consts::CREDS_SCOPE_LABEL)
            .map(String::as_str),
        Some(crate::consts::CREDS_SCOPE_CR)
    );
    let ann = s.metadata.annotations.as_ref().unwrap();
    assert_eq!(
        ann.get(PROJECTED_FROM_ANNOTATION).map(String::as_str),
        Some("kopiur-system/repo-pw")
    );
    assert!(ann.contains_key(crate::consts::PROJECTED_AT_ANNOTATION));
}

/// The sweep pins every delete to the `resourceVersion` it classified, so a
/// run that re-projects between the sweep's LIST and its DELETE must bump that
/// `resourceVersion` or the sweep will delete a Secret a live Job is about to
/// load. A force-SSA of a byte-identical object is a no-op at the apiserver —
/// no write, no RV bump — and everything else here is a pure function of
/// (name, ns, owner, source). `projected-at` is the ONLY moving part, so this
/// inequality is what makes that precondition real. Do not "optimize" it away.
#[test]
fn reprojection_differs_so_the_apply_is_a_real_write() {
    let src = Secret {
        metadata: ObjectMeta {
            name: Some("repo-pw".into()),
            namespace: Some("kopiur-system".into()),
            ..Default::default()
        },
        ..Default::default()
    };
    let t0 = chrono::DateTime::from_timestamp(1_700_000_000, 0).unwrap();
    let t1 = chrono::DateTime::from_timestamp(1_700_003_600, 0).unwrap();

    let first = build_projected_secret("app-creds-0", "team-a", owner("app"), &src, t0);
    let second = build_projected_secret("app-creds-0", "team-a", owner("app"), &src, t1);

    assert_ne!(
        first.metadata.annotations, second.metadata.annotations,
        "a re-projection must produce a different object, or the SSA no-ops \
             and the sweep's resourceVersion precondition cannot fire"
    );
    // Everything a consumer reads is still identical — only the clock moved.
    assert_eq!(first.data, second.data);
    assert_eq!(first.metadata.labels, second.metadata.labels);
}

#[test]
fn source_missing_message_is_actionable() {
    let msg = projection_source_missing_message("repo-pw", "kopiur-system", "team-a", &ctx());
    // names what, where (source), why (cannot project to job ns), and how to fix.
    assert!(msg.contains("`repo-pw`"));
    assert!(msg.contains("`kopiur-system`"));
    assert!(msg.contains("`team-a`"));
    assert!(msg.contains("ClusterRepository `shared`"));
    assert!(msg.contains("KOPIA_PASSWORD"));
}

#[test]
fn unresolved_ns_message_points_at_explicit_namespace() {
    let msg = projection_unresolved_ns_message("repo-pw", &ctx());
    assert!(msg.contains("no resolvable source namespace"));
    assert!(msg.contains("explicit `namespace`"));
    assert!(msg.contains("spec.credentialProjection"));
}

#[test]
fn apply_403_maps_to_rbac_toggle_hint() {
    let mapped = map_projection_apply_error(api_error(403), "job-creds-0", "team-a");
    match mapped {
        Error::MissingDependency(m) => {
            assert!(m.contains("HTTP 403"));
            assert!(m.contains("features.credentialProjection.enabled: true"));
            assert!(m.contains("`job-creds-0`"));
        }
        other => panic!("expected MissingDependency, got {other:?}"),
    }
}

#[test]
fn non_403_error_passes_through_unchanged() {
    assert!(matches!(
        map_projection_apply_error(api_error(500), "job-creds-0", "team-a"),
        Error::Kube(_)
    ));
}
