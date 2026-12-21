use super::*;

/// #382 M4: the Snapshot→policy trigger mapper runs over a METADATA-ONLY
/// watch event (the full-object decode was pure waste — only the config
/// label and namespace feed the mapping). Pin the mapping matrix.
#[test]
fn snapshot_meta_maps_to_owning_policy_via_config_label() {
    use kopiur_api::Snapshot;

    fn meta(name: &str, ns: Option<&str>, label: Option<&str>) -> PartialObjectMeta<Snapshot> {
        let mut metadata = serde_json::json!({ "name": name });
        if let Some(ns) = ns {
            metadata["namespace"] = ns.into();
        }
        if let Some(v) = label {
            metadata["labels"] = serde_json::json!({ crate::consts::CONFIG_LABEL: v });
        }
        serde_json::from_value(serde_json::json!({
            "apiVersion": "kopiur.home-operations.com/v1alpha1",
            "kind": "Snapshot",
            "metadata": metadata,
        }))
        .expect("snapshot meta fixture")
    }

    let (store, _writer) = kube::runtime::reflector::store::<SnapshotPolicy>();
    // Labeled + namespaced → the owning policy in the Snapshot's namespace
    // (a value that fits IS the name; no store lookup needed).
    let mapped = snapshot_meta_to_policy(&store, &meta("s1", Some("apps"), Some("daily")))
        .expect("labeled snapshot maps");
    assert_eq!(mapped.name, "daily");
    assert_eq!(mapped.namespace.as_deref(), Some("apps"));
    // No config label (discovered / raw-applied rows) → no trigger.
    assert!(snapshot_meta_to_policy(&store, &meta("s2", Some("apps"), None)).is_none());
    // No namespace (defensive; Snapshots are namespaced) → no trigger.
    assert!(snapshot_meta_to_policy(&store, &meta("s3", None, Some("daily"))).is_none());

    // #887: a policy name over 63 characters is stamped HASHED, so the label
    // value cannot be read back as the name. The mapper resolves it against
    // the policy store instead (a raw ref would enqueue a policy that does
    // not exist, and retention would never re-run promptly).
    let long = "p".repeat(100);
    let (store, mut writer) = kube::runtime::reflector::store::<SnapshotPolicy>();
    for (ns, name) in [
        ("apps", long.as_str()),
        ("other", long.as_str()),
        ("apps", "daily"),
    ] {
        let policy: SnapshotPolicy = serde_json::from_value(serde_json::json!({
            "apiVersion": "kopiur.home-operations.com/v1alpha1",
            "kind": "SnapshotPolicy",
            "metadata": { "name": name, "namespace": ns },
            "spec": { "repository": { "name": "repo" } },
        }))
        .expect("policy fixture");
        writer.apply_watcher_event(&kube::runtime::watcher::Event::Apply(policy));
    }
    let hashed = kopiur_api::naming::label_value(&long);
    let mapped = snapshot_meta_to_policy(&store, &meta("s4", Some("apps"), Some(&hashed)))
        .expect("hashed label maps");
    assert_eq!(mapped.name, long, "resolved to the real (long) policy name");
    assert_eq!(mapped.namespace.as_deref(), Some("apps"));
}

/// A `Namespace` metadata event, as the namespace watch delivers it.
fn ns_event(name: &str) -> PartialObjectMeta<Namespace> {
    serde_json::from_value(serde_json::json!({
        "apiVersion": "v1",
        "kind": "Namespace",
        "metadata": { "name": name },
    }))
    .expect("namespace meta fixture")
}

/// A Restore in `ns` at `phase` (`None` = no status at all), carrying NO
/// conditions — exactly what the reflector holds when the Namespace event beats
/// its ingestion of the controller's own `MoverPermitted=False` echo (#194).
fn restore_at(name: &str, ns: &str, phase: Option<&str>) -> Restore {
    let mut v = serde_json::json!({
        "apiVersion": "kopiur.home-operations.com/v1alpha1",
        "kind": "Restore",
        "metadata": { "name": name, "namespace": ns },
        "spec": {
            "source": { "snapshotRef": { "name": "b" } },
            "target": { "pvcRef": { "name": "t" } }
        },
    });
    if let Some(p) = phase {
        v["status"] = serde_json::json!({ "phase": p });
    }
    serde_json::from_value(v).expect("restore fixture")
}

/// #194: the namespace mapper must not depend on the controller's own
/// `MoverPermitted=False` echo having reached the store. A not-yet-launched
/// Restore with NO conditions is still re-enqueued when the opt-in lands;
/// launched/terminal ones and other namespaces are not.
#[test]
fn namespace_mapper_enqueues_unlaunched_restores_without_the_echo() {
    use kube::runtime::reflector::store;
    use kube::runtime::watcher::Event;
    let (reader, mut writer) = store::<Restore>();
    for r in [
        restore_at("pending-no-conds", "media", Some("Pending")),
        restore_at("no-status", "media", None),
        restore_at("resolving", "media", Some("Resolving")),
        restore_at("restoring", "media", Some("Restoring")),
        restore_at("completed", "media", Some("Completed")),
        restore_at("failed", "media", Some("Failed")),
        restore_at("future-phase", "media", Some("Staging")),
        restore_at("pending-elsewhere", "other", Some("Pending")),
    ] {
        writer.apply_watcher_event(&Event::Apply(r));
    }
    let mut hits: Vec<String> = namespace_to_restores(&reader, &ns_event("media"))
        .into_iter()
        .map(|r| r.name)
        .collect();
    hits.sort();
    assert_eq!(hits, vec!["no-status", "pending-no-conds", "resolving"]);
}

/// #194, Snapshot side: same contract, and the hundreds of retained GFS
/// Snapshots (Succeeded/Discovered/…) in a namespace are never enqueued.
#[test]
fn namespace_mapper_enqueues_unlaunched_snapshots_without_the_echo() {
    use kopiur_api::snapshot::SnapshotPhase;
    use kube::runtime::reflector::store;
    use kube::runtime::watcher::Event;
    let at = |name: &str, ns: &str, phase: Option<SnapshotPhase>| {
        let mut s = snap(name, false, true, None);
        s.metadata.namespace = Some(ns.into());
        if let Some(st) = s.status.as_mut() {
            st.phase = phase;
        }
        s
    };
    let (reader, mut writer) = store::<Snapshot>();
    for s in [
        at("pending-no-conds", "media", Some(SnapshotPhase::Pending)),
        at("no-phase", "media", None),
        at("running", "media", Some(SnapshotPhase::Running)),
        at("succeeded", "media", Some(SnapshotPhase::Succeeded)),
        at("discovered", "media", Some(SnapshotPhase::Discovered)),
        at("pending-elsewhere", "other", Some(SnapshotPhase::Pending)),
    ] {
        writer.apply_watcher_event(&Event::Apply(s));
    }
    let mut hits: Vec<String> = namespace_to_snapshots(&reader, &ns_event("media"))
        .into_iter()
        .map(|r| r.name)
        .collect();
    hits.sort();
    assert_eq!(hits, vec!["no-phase", "pending-no-conds"]);
}

#[test]
fn restore_awaiting_launch_is_pre_launch_phases_only() {
    assert!(restore_awaiting_launch(&restore_at("a", "n", None)));
    assert!(restore_awaiting_launch(&restore_at(
        "a",
        "n",
        Some("Pending")
    )));
    assert!(restore_awaiting_launch(&restore_at(
        "a",
        "n",
        Some("Resolving")
    )));
    for p in ["Restoring", "Completed", "Failed", "Staging"] {
        assert!(
            !restore_awaiting_launch(&restore_at("a", "n", Some(p))),
            "{p}"
        );
    }
    let mut deleting = restore_at("a", "n", Some("Pending"));
    deleting.metadata.deletion_timestamp =
        Some(k8s_openapi::apimachinery::pkg::apis::meta::v1::Time(
            k8s_openapi::jiff::Timestamp::from_second(1_700_000_000).unwrap(),
        ));
    assert!(!restore_awaiting_launch(&deleting));
}

// --- M4: repository -> deleting Snapshots (ack drain) ----------------

fn snap(name: &str, deleting: bool, finalizer: bool, pin: Option<RepositoryRef>) -> Snapshot {
    use kopiur_api::snapshot::{ResolvedSnapshot, SnapshotSpec, SnapshotStatus};
    let mut s = Snapshot::new(
        name,
        SnapshotSpec {
            repository: None,
            source: None,
            policy_ref: None,
            tags: None,
            failure_policy: None,
            deletion_policy: None,
            on_schedule_delete: None,
            pin: false,
            mover: None,
            description: None,
        },
    );
    s.metadata.namespace = Some("media".into());
    if finalizer {
        s.metadata.finalizers = Some(vec![crate::consts::SNAPSHOT_CLEANUP_FINALIZER.to_string()]);
    }
    if deleting {
        s.metadata.deletion_timestamp = Some(k8s_openapi::apimachinery::pkg::apis::meta::v1::Time(
            k8s_openapi::jiff::Timestamp::from_second(1_700_000_000).unwrap(),
        ));
    }
    s.status = Some(SnapshotStatus {
        resolved: pin.map(|p| ResolvedSnapshot {
            repository: Some(p),
            sources: vec![],
            credential_projection: None,
            cache: None,
        }),
        ..Default::default()
    });
    s
}

#[test]
fn deleting_snapshot_repo_match_pins_unpinned_and_excludes_non_deleting() {
    let pinned_here = rref(RepositoryKind::Repository, "nas", Some("backups"));
    // Pinned to this repo + deleting + finalizer → matched.
    let s = snap("a", true, true, Some(pinned_here.clone()));
    assert!(snapshot_awaiting_deletion(&s));
    assert!(deleting_snapshot_targets_repository(&s, "backups", "nas"));
    // Unpinned + deleting → included (conservative).
    let s = snap("b", true, true, None);
    assert!(deleting_snapshot_targets_repository(&s, "backups", "nas"));
    // Pinned to a DIFFERENT repo → excluded.
    let other = rref(RepositoryKind::Repository, "nas", Some("other-ns"));
    let s = snap("c", true, true, Some(other));
    assert!(!deleting_snapshot_targets_repository(&s, "backups", "nas"));
    // Not deleting, or no finalizer → not an ack-drain candidate.
    assert!(!snapshot_awaiting_deletion(&snap("d", false, true, None)));
    assert!(!snapshot_awaiting_deletion(&snap("e", true, false, None)));
    // A ClusterRepository pin never matches a namespaced Repository event.
    let cpin = rref(RepositoryKind::ClusterRepository, "nas", None);
    let s = snap("f", true, true, Some(cpin));
    assert!(!deleting_snapshot_targets_repository(&s, "backups", "nas"));
}

// --- M5 (#345): repository -> pending Snapshots (readiness-gate resume) ---

fn snap_in_phase(
    name: &str,
    phase: Option<kopiur_api::snapshot::SnapshotPhase>,
    deleting: bool,
) -> Snapshot {
    use kopiur_api::snapshot::{SnapshotSpec, SnapshotStatus};
    let mut s = Snapshot::new(
        name,
        SnapshotSpec {
            repository: None,
            source: None,
            policy_ref: None,
            tags: None,
            failure_policy: None,
            deletion_policy: None,
            on_schedule_delete: None,
            pin: false,
            mover: None,
            description: None,
        },
    );
    s.metadata.namespace = Some("media".into());
    if deleting {
        s.metadata.deletion_timestamp = Some(k8s_openapi::apimachinery::pkg::apis::meta::v1::Time(
            k8s_openapi::jiff::Timestamp::from_second(1_700_000_000).unwrap(),
        ));
    }
    s.status = phase.map(|p| SnapshotStatus {
        phase: Some(p),
        ..Default::default()
    });
    s
}

#[test]
fn pending_snapshot_mapper_matches_only_pre_launch_non_deleting() {
    use kopiur_api::snapshot::SnapshotPhase;
    // Pending — and a freshly created Snapshot with no status at all — are
    // the readiness gate's parking set: matched.
    assert!(snapshot_awaiting_launch(&snap_in_phase(
        "a",
        Some(SnapshotPhase::Pending),
        false
    )));
    assert!(snapshot_awaiting_launch(&snap_in_phase("b", None, false)));
    // Launched / settled phases are never re-gated: skipped.
    for phase in [
        SnapshotPhase::Running,
        SnapshotPhase::Succeeded,
        SnapshotPhase::Failed,
        SnapshotPhase::Deleting,
        SnapshotPhase::Discovered,
    ] {
        assert!(
            !snapshot_awaiting_launch(&snap_in_phase("c", Some(phase.clone()), false)),
            "{phase:?} must not map as pending"
        );
    }
    // Deleting (even while the phase still reads Pending) is the ack-drain
    // mappers' business, not this one's.
    assert!(!snapshot_awaiting_launch(&snap_in_phase(
        "d",
        Some(SnapshotPhase::Pending),
        true
    )));
}

#[test]
fn pending_snapshot_mapper_is_a_namespace_broadcast() {
    use kopiur_api::snapshot::SnapshotPhase;
    // A pre-launch Snapshot carries no repository reference (spec has only
    // policyRef; status.resolved.repository is pinned at launch), so the
    // namespaced mapper matches by NAMESPACE, not by ref.
    let s = snap_in_phase("a", Some(SnapshotPhase::Pending), false);
    assert!(pending_snapshot_in_namespace(&s, "media"));
    // A repository in another namespace does not enqueue it.
    assert!(!pending_snapshot_in_namespace(&s, "other"));
    // Non-pending never matches regardless of namespace.
    let s = snap_in_phase("b", Some(SnapshotPhase::Succeeded), false);
    assert!(!pending_snapshot_in_namespace(&s, "media"));
}
