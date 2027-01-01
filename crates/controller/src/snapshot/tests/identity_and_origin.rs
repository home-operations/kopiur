use super::*;

// --- matches_snapshot_identity: the resolve_succeeded_snapshot predicate ---
// (M0a: same path alone must never cross-match a different source's snapshot)

fn list_entry(
    id: &str,
    path: &str,
    user_name: &str,
    host: &str,
) -> kopiur_kopia::SnapshotListEntry {
    let now = chrono::Utc::now();
    kopiur_kopia::SnapshotListEntry {
        id: id.to_string(),
        source: kopiur_kopia::SnapshotSource {
            host: host.into(),
            user_name: user_name.into(),
            path: path.to_string(),
        },
        description: String::new(),
        start_time: now,
        end_time: now,
        stats: Default::default(),
        root_entry: None,
        retention_reason: vec![],
        tags: Default::default(),
        incomplete: None,
    }
}

fn identity_of(
    username: &str,
    hostname: &str,
    source_path: &str,
) -> kopiur_api::identity::RecordedIdentity {
    let recorded = kopiur_api::common::ResolvedIdentity {
        username: username.into(),
        hostname: hostname.into(),
        source_path: Some(source_path.into()),
    };
    kopiur_api::identity::RecordedIdentity::already_recorded(&recorded).unwrap()
}

#[test]
fn matches_snapshot_identity_excludes_same_path_different_identity() {
    // The exact hazard this predicate exists to close: two sources (e.g.
    // different namespaces, or different clusters sharing a repository)
    // wrote to the SAME path. Path alone must not match.
    let identity = identity_of("app", "cluster-a", "/pvc/data");
    let entry = list_entry("theirs", "/pvc/data", "someone-else", "cluster-b");
    assert!(!matches_snapshot_identity(&entry, &identity));
}

#[test]
fn matches_snapshot_identity_accepts_same_path_same_identity() {
    let identity = identity_of("app", "cluster-a", "/pvc/data");
    let entry = list_entry("mine", "/pvc/data", "app", "cluster-a");
    assert!(matches_snapshot_identity(&entry, &identity));
}

#[test]
fn matches_snapshot_identity_excludes_different_path_same_identity() {
    // Identity alone isn't sufficient either — path still has to match.
    let identity = identity_of("app", "cluster-a", "/pvc/data");
    let entry = list_entry("elsewhere", "/pvc/other", "app", "cluster-a");
    assert!(!matches_snapshot_identity(&entry, &identity));
}

// --- pinned_repository_ref (status.resolved freezes the run's repo) ------

#[test]
fn pinned_ref_defaults_a_namespaced_repository_to_the_recipe_namespace() {
    use kopiur_api::common::{RepositoryKind, RepositoryRef};
    let r = RepositoryRef {
        kind: RepositoryKind::Repository,
        name: "nas".into(),
        namespace: None,
    };
    let pinned = pinned_repository_ref(&r, "billing");
    assert_eq!(pinned.namespace.as_deref(), Some("billing"));
    // An explicit cross-namespace ref is preserved as-is.
    let r = RepositoryRef {
        namespace: Some("storage".into()),
        ..r
    };
    assert_eq!(
        pinned_repository_ref(&r, "billing").namespace.as_deref(),
        Some("storage")
    );
}

#[test]
fn pinned_ref_never_pins_a_namespace_for_cluster_repositories() {
    use kopiur_api::common::{RepositoryKind, RepositoryRef};
    // The webhook forbids `namespace` on ClusterRepository refs; the pinned
    // ref must stay valid against the same validator.
    let r = RepositoryRef {
        kind: RepositoryKind::ClusterRepository,
        name: "shared".into(),
        namespace: Some("ignored".into()),
    };
    assert_eq!(pinned_repository_ref(&r, "billing").namespace, None);
}

// --- resolved_run_status (status.resolved frozen at run time, ADR §3.4) --

#[test]
fn resolved_run_status_pins_repository_and_concrete_source() {
    use kopiur_api::snapshot_policy::{PvcSource, Source};
    let cfg = config_with_source(
        "media",
        Source {
            pvc: Some(PvcSource {
                name: "media-data".into(),
            }),
            pvc_selector: None,
            nfs: None,
            source_path_override: None,
            source_path_strategy: None,
            ..Default::default()
        },
    );
    let repo = resolved_s3_repo();
    let (ws, _, _, _) =
        build_backup_run(&dummy_backup(), &cfg, &repo, "media-ns", "media").unwrap();
    let resolved = resolved_run_status(
        &cfg,
        "media-ns",
        &ws,
        kopiur_api::single_repository_ref(&cfg.spec).unwrap(),
        Default::default(),
    );
    // The deletion path re-resolves the repo from this pinned ref alone, so
    // it must carry the namespace the recipe resolved against.
    let pinned = resolved.repository.expect("repository pinned");
    assert_eq!(pinned.name, "repo");
    assert_eq!(pinned.namespace.as_deref(), Some("media-ns"));
    // ...and the concrete source the run snapshotted.
    assert_eq!(resolved.sources.len(), 1);
    assert_eq!(
        resolved.sources[0].pvc.as_deref(),
        Some("media-ns/media-data")
    );
    assert_eq!(
        resolved.sources[0].source_path.as_deref(),
        Some(ws.identity.source_path.as_str())
    );
}

// --- resolve_origin: status-first precedence over the origin label (M5) ----

/// A bare `Snapshot` with `status.origin`/the origin label set as given, for
/// exercising [`resolve_origin`]'s precedence. `None`/`None` mirrors a raw
/// `kubectl create` (no status yet, no label stamped).
fn backup_with_origin(status_origin: Option<Origin>, label: Option<&str>) -> Snapshot {
    let mut backup = dummy_backup();
    if let Some(o) = status_origin {
        backup.status = Some(kopiur_api::snapshot::SnapshotStatus {
            origin: Some(o),
            ..Default::default()
        });
    }
    if let Some(l) = label {
        backup
            .labels_mut()
            .insert(crate::consts::ORIGIN_LABEL.to_string(), l.to_string());
    }
    backup
}

#[test]
fn resolve_origin_defaults_to_manual_with_no_status_or_label() {
    assert_eq!(
        resolve_origin(&backup_with_origin(None, None)),
        Some(Origin::Manual)
    );
}

#[test]
fn resolve_origin_status_wins_over_a_conflicting_label() {
    // status.origin is canonical: a stale/mismatched `discovered` label (e.g.
    // from before an M6 adoption re-stamped status) must never demote an
    // already-adopted row back to Discovered.
    let backup = backup_with_origin(Some(Origin::Adopted), Some("discovered"));
    assert_eq!(resolve_origin(&backup), Some(Origin::Adopted));
}

#[test]
fn resolve_origin_reads_adopted_from_the_label_when_status_is_unset() {
    // Label-only adoption (status not yet stamped, e.g. mid-reconcile) still
    // resolves to Adopted — the label is the fallback, not just Discovered's.
    let backup = backup_with_origin(None, Some("adopted"));
    assert_eq!(resolve_origin(&backup), Some(Origin::Adopted));
}

#[test]
fn resolve_origin_every_canonical_label_value_resolves() {
    // Driven off Origin::ALL so a new variant (e.g. `replicated`) cannot ship
    // without label-fallback resolution.
    for origin in Origin::ALL {
        let backup = backup_with_origin(None, Some(origin.label_value()));
        assert_eq!(resolve_origin(&backup), Some(*origin), "{origin:?}");
    }
}

#[test]
fn resolve_origin_unrecognized_label_is_none_never_manual() {
    // THE safety fix: an origin label this build cannot parse (typo, forgery,
    // or a NEWER operator's value during version skew) must resolve to None —
    // the old `_ => Origin::Manual` arm routed such a row into the backup-run
    // machinery and minted a mover Job for a foreign snapshot.
    for garbage in ["Replicated", "frobnicated", "", "manual "] {
        let backup = backup_with_origin(None, Some(garbage));
        assert_eq!(resolve_origin(&backup), None, "{garbage:?}");
    }
    // status.origin stays canonical: a decoded status wins over a broken label.
    let backup = backup_with_origin(Some(Origin::Scheduled), Some("frobnicated"));
    assert_eq!(resolve_origin(&backup), Some(Origin::Scheduled));
}

// --- needs_terminal_pin: shared idempotence gate for the Discovered/Adopted
// steady-state pin arms (M5) -------------------------------------------------
//
// `reconcile_inner`'s `pin_discovered_row`/`pin_catalog_row` are thin async IO
// wrappers around a `snapshot_ready_status` patch; the one piece of actual
// decision logic they contain — whether a patch is needed at all this pass —
// is this pure predicate, extracted so the "only pin when unset/divergent,
// never re-patch once converged" idempotence is unit-tested without a cluster.
// The wrapper functions' IO (the patch calls, `ensure_finalizer`, the terminal
// requeue) is exercised live by the M8 e2e suite, not here.

#[test]
fn needs_terminal_pin_true_when_phase_unset() {
    assert!(super::plan::needs_terminal_pin(
        None,
        &SnapshotPhase::Discovered
    ));
    assert!(super::plan::needs_terminal_pin(
        None,
        &SnapshotPhase::Succeeded
    ));
}

#[test]
fn needs_terminal_pin_true_when_phase_diverges_from_target() {
    assert!(super::plan::needs_terminal_pin(
        Some(&SnapshotPhase::Pending),
        &SnapshotPhase::Succeeded
    ));
    assert!(super::plan::needs_terminal_pin(
        Some(&SnapshotPhase::Succeeded),
        &SnapshotPhase::Discovered
    ));
}

#[test]
fn needs_terminal_pin_false_once_converged() {
    // The idempotence both `pin_discovered_row` and `pin_catalog_row` rely on:
    // once the observed phase matches the arm's own target, no further patch.
    assert!(!super::plan::needs_terminal_pin(
        Some(&SnapshotPhase::Discovered),
        &SnapshotPhase::Discovered
    ));
    assert!(!super::plan::needs_terminal_pin(
        Some(&SnapshotPhase::Succeeded),
        &SnapshotPhase::Succeeded
    ));
}

#[test]
fn adopted_row_has_provenance_gates_the_succeeded_pin() {
    use kopiur_api::common::ResolvedIdentity;
    use kopiur_api::snapshot::{SnapshotInfo, SnapshotStatus};
    // I1: a user-applied BARE `origin: adopted` label with NO `status.snapshot`
    // resolves `Adopted` (label fallback) but carries NO controller-written
    // provenance — `pin_catalog_row` must NOT pin it `Succeeded`. A phantom
    // Succeeded row would enter GFS retention (displacing a real snapshot) and set
    // `has_history` (suppressing a recreated policy's scan). On HEAD
    // `pin_adopted_row` pinned ANY Adopted-resolving row.
    let forged = backup_with_origin(None, Some("adopted"));
    assert_eq!(resolve_origin(&forged), Some(Origin::Adopted));
    assert!(
        !super::plan::adopted_row_has_provenance(&forged),
        "a bare origin:adopted label carries no provenance"
    );
    // A genuine adopted row (adopt_one wrote `status.snapshot`) IS pinned.
    let mut genuine = dummy_backup();
    genuine.status = Some(SnapshotStatus {
        origin: Some(Origin::Adopted),
        snapshot: Some(SnapshotInfo {
            kopia_snapshot_id: "k-abc".into(),
            identity: ResolvedIdentity {
                username: "u".into(),
                hostname: "h".into(),
                source_path: Some("/d".into()),
            },
            description: None,
        }),
        ..Default::default()
    });
    assert!(
        super::plan::adopted_row_has_provenance(&genuine),
        "a controller-written adopted row carries provenance"
    );
}

// --- resolve_succeeded_snapshot's in-process gate (X-11) ---

#[test]
fn resolve_succeeded_snapshot_skips_volume_backed_fs() {
    // A PVC/NFS-backed filesystem's path exists only inside the mover pod: no
    // in-process connect (so no Secret read, no kopia call — the function
    // returns Ok(None) before either). Object stores likewise. Only a bare
    // path is connected, at that path.
    let backend = |v: serde_json::Value| -> Backend { serde_json::from_value(v).unwrap() };
    let pvc = backend(serde_json::json!({
        "filesystem": { "path": "/repo", "volume": { "pvc": { "name": "repo-pvc" } } }
    }));
    let nfs = backend(serde_json::json!({
        "filesystem": { "path": "/repo", "volume": { "nfs": { "server": "nas", "path": "/x" } } }
    }));
    let s3 = backend(serde_json::json!({ "s3": { "bucket": "b" } }));
    assert_eq!(in_process_lookup_connect(&pvc), None);
    assert_eq!(in_process_lookup_connect(&nfs), None);
    assert_eq!(in_process_lookup_connect(&s3), None);
    let bare = backend(serde_json::json!({ "filesystem": { "path": "/repo" } }));
    assert_eq!(
        in_process_lookup_connect(&bare),
        Some(kopiur_kopia::ConnectSpec::Filesystem {
            path: "/repo".into()
        })
    );
}
