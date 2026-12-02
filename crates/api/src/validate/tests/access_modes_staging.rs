use super::*;

// --- validate_access_modes (shared: staging + restore target) ---

#[test]
fn access_modes_accept_canonical_unique_lists() {
    use crate::common::PvcAccessMode as M;
    assert!(validate_access_modes("f", &[]).is_empty());
    assert!(validate_access_modes("f", &[M::ReadOnlyMany]).is_empty());
    assert!(validate_access_modes("f", &[M::ReadWriteOnce, M::ReadWriteMany]).is_empty());
    // RWOP alone is exactly what the apiserver allows.
    assert!(validate_access_modes("f", &[M::ReadWriteOncePod]).is_empty());
}

#[test]
fn access_modes_reject_unknown_with_the_value_and_valid_set_quoted() {
    use crate::common::PvcAccessMode as M;
    let errs = validate_access_modes(
        "spec.staging.accessModes",
        &[M::Unknown("ReadWriteOnze".into())],
    );
    assert_eq!(errs.len(), 1, "{errs:?}");
    let msg = errs[0].to_string();
    assert!(msg.contains("spec.staging.accessModes[0]"), "{msg}");
    assert!(
        msg.contains("ReadWriteOnze"),
        "the bad value must be quoted: {msg}"
    );
    assert!(
        msg.contains("ReadWriteOnce") && msg.contains("ReadWriteOncePod"),
        "the valid set must be listed: {msg}"
    );
}

#[test]
fn access_modes_reject_duplicates_and_rwop_combinations() {
    use crate::common::PvcAccessMode as M;
    let errs = validate_access_modes("f", &[M::ReadWriteOnce, M::ReadWriteOnce]);
    assert_eq!(errs.len(), 1, "{errs:?}");
    assert!(errs[0].to_string().contains("duplicate"), "{errs:?}");

    // The apiserver invariant: RWOP must be the sole mode — caught at admission
    // instead of wedging the first run in a PVC-create retry loop.
    let errs = validate_access_modes("f", &[M::ReadWriteOncePod, M::ReadOnlyMany]);
    assert_eq!(errs.len(), 1, "{errs:?}");
    assert!(errs[0].to_string().contains("ReadWriteOncePod"), "{errs:?}");
}

// --- validate_staging: staged-PVC overrides need a staged PVC to act on ---

#[test]
fn staging_overrides_accepted_for_snapshot_and_clone_pvc_sources() {
    for method in ["Snapshot", "Clone"] {
        let spec: SnapshotPolicySpec = crate::testutil::from_yaml(&format!(
            "repository: {{ kind: Repository, name: r }}\n\
             copyMethod: {method}\n\
             sources: [ {{ pvc: {{ name: data }} }} ]\n\
             staging: {{ storageClassName: cephfs-shallow, accessModes: [ReadOnlyMany] }}\n"
        ));
        assert!(
            validate_backup_config(&spec).is_empty(),
            "{method} + overrides must be valid"
        );
    }
}

#[test]
fn staging_overrides_rejected_for_direct_copy_method() {
    let spec: SnapshotPolicySpec = crate::testutil::from_yaml(
        "repository: { kind: Repository, name: r }\n\
         copyMethod: Direct\n\
         sources: [ { pvc: { name: data } } ]\n\
         staging: { storageClassName: cephfs-shallow }\n",
    );
    let errs = validate_backup_config(&spec);
    let msg = errs
        .iter()
        .map(|e| e.to_string())
        .collect::<Vec<_>>()
        .join("\n");
    assert!(msg.contains("spec.staging.storageClassName"), "{msg}");
    assert!(msg.contains("Direct"), "{msg}");
    assert!(
        msg.contains("Snapshot/Clone"),
        "the fix must be named: {msg}"
    );

    // Direct + a bare staging.timeout stays admitted (pre-existing leniency:
    // tightening it would reject persisted objects on re-apply).
    let spec: SnapshotPolicySpec = crate::testutil::from_yaml(
        "repository: { kind: Repository, name: r }\n\
         copyMethod: Direct\n\
         sources: [ { pvc: { name: data } } ]\n\
         staging: { timeout: 5m }\n",
    );
    assert!(validate_backup_config(&spec).is_empty());
}

#[test]
fn staging_overrides_rejected_for_nfs_but_honored_for_pvc_selector_sources() {
    // NFS is read directly, never staged.
    let spec: SnapshotPolicySpec = crate::testutil::from_yaml(
        "repository: { kind: Repository, name: r }\n\
         sources: [ { nfs: { server: nas.lan, path: /export/data } } ]\n\
         staging: { accessModes: [ReadOnlyMany] }\n",
    );
    let errs = validate_backup_config(&spec);
    let msg = errs
        .iter()
        .map(|e| e.to_string())
        .collect::<Vec<_>>()
        .join("\n");
    assert!(msg.contains("spec.staging.accessModes"), "{msg}");
    assert!(msg.contains("NFS"), "{msg}");

    // A pvcSelector source used to be rejected here for "not being CSI-staged".
    // That was only true because the selector was never implemented (#346): each
    // expanded member is now an ordinary single-PVC Snapshot and stages exactly
    // like one, so the override applies to every member and must be ACCEPTED.
    let spec: SnapshotPolicySpec = crate::testutil::from_yaml(
        "repository: { kind: Repository, name: r }\n\
         sources: [ { pvcSelector: { labelSelector: { matchLabels: { app: pg } } } } ]\n\
         groupBy: None\n\
         staging: { storageClassName: cephfs-shallow }\n",
    );
    let errs = validate_backup_config(&spec);
    let msg = errs
        .iter()
        .map(|e| e.to_string())
        .collect::<Vec<_>>()
        .join("\n");
    assert!(
        !msg.contains("staging"),
        "a selector source now stages per member: {msg}"
    );
}

#[test]
fn a_source_path_override_on_a_selector_stays_admissible() {
    // #456 review: refusing this combination parked a configuration that
    // genuinely works. A pure validator cannot see how many PVCs the selector
    // currently matches, and the two cases are not the same:
    //
    //  * ONE matched PVC: the override wins, there is no path COLLISION for
    //    `expand_sources` to refuse, the backup is minted and real snapshots
    //    exist at that path. A working single-volume policy with a custom path.
    //  * TWO OR MORE: `expand_sources` refuses the RUN (its collision check),
    //    so no further snapshot is minted. The signal there is the refused
    //    backup, not verification: a policy that WAS working still has
    //    snapshots at that path, so verification keeps passing (it fails only
    //    where the path never received a backup).
    //
    // Refusing both would have parked the whole policy on upgrade —
    // `reconcile_inner` validates first and returns on the first error, so
    // retention pruning, adoption, status and the repository summary would stop
    // too. The run-time refusal already catches the broken case, loudly, at the
    // moment it becomes broken.
    let source: Source = crate::testutil::from_yaml(
        "pvcSelector: { labelSelector: { matchLabels: { app: pg } } }\nsourcePathOverride: /data\n",
    );
    assert!(
        validate_source(&source).is_ok(),
        "a selector + sourcePathOverride must stay admissible: it works for one matched PVC"
    );
    let spec: SnapshotPolicySpec = crate::testutil::from_yaml(
        "repository: { kind: Repository, name: r }\n\
         groupBy: None\n\
         sources: [ { pvcSelector: { labelSelector: { matchLabels: { app: pg } } }, \
                      sourcePathOverride: /data } ]\n",
    );
    assert!(
        validate_backup_config(&spec).is_empty(),
        "admission must not park such a policy: {:?}",
        validate_backup_config(&spec)
            .iter()
            .map(|e| e.to_string())
            .collect::<Vec<_>>()
    );
}

#[test]
fn a_one_pvc_selector_with_an_override_expands_to_that_override_path() {
    // The working case, end to end on the pure kernel: ONE matched PVC, so no
    // collision, and the member's kopia source path IS the override — which is
    // what the backup writes and therefore what verification must check.
    use crate::expand::{effective_source, expand_sources, strategy_for};
    use crate::snapshot::PvcTargetRef;
    let policy: crate::SnapshotPolicy = serde_json::from_value(serde_json::json!({
        "apiVersion": "kopiur.home-operations.com/v1alpha1",
        "kind": "SnapshotPolicy",
        "metadata": { "name": "pg", "namespace": "apps" },
        "spec": {
            "repository": { "name": "r" },
            "groupBy": "None",
            "sources": [{
                "pvcSelector": { "labelSelector": { "matchLabels": { "app": "pg" } } },
                "sourcePathOverride": "/data",
            }],
        },
    }))
    .expect("typed policy");
    let matched = std::collections::BTreeMap::from([(
        0usize,
        vec![PvcTargetRef {
            namespace: "apps".into(),
            name: "only".into(),
        }],
    )]);
    let members = expand_sources(&policy, "pg-1", &matched)
        .expect("one matched PVC cannot collide with itself")
        .expect("a selector policy expands");
    assert_eq!(members.len(), 1);
    let eff = effective_source(&policy, Some(&members[0].source)).expect("effective");
    assert_eq!(
        eff.kopia_source_path(strategy_for(&policy.spec.sources[eff.index]))
            .as_deref(),
        Some("/data"),
        "the override wins over the strategy, so this is the path the backup writes"
    );

    // Add a SECOND matching PVC and the same expansion is refused — both would
    // land on `/data`, merging two volumes' histories into one stream.
    let matched = std::collections::BTreeMap::from([(
        0usize,
        vec![
            PvcTargetRef {
                namespace: "apps".into(),
                name: "one".into(),
            },
            PvcTargetRef {
                namespace: "apps".into(),
                name: "two".into(),
            },
        ],
    )]);
    let err = expand_sources(&policy, "pg-1", &matched)
        .expect_err("two members on one path must be refused at run time");
    let msg = err.to_string();
    assert!(msg.contains("/data"), "{msg}");
    // The remedy must be the one that actually applies. `sourcePathStrategy` is
    // NEVER consulted while an override is set (the override wins at
    // `kopia_source_path`'s first branch), so "set sourcePathStrategy:
    // PvcNamespacedName" — the message for a strategy-derived collision —
    // would be a fix that changes nothing.
    assert!(
        msg.contains("sourcePathOverride"),
        "the message must name the override as the cause: {msg}"
    );
    assert!(
        msg.contains("remove that `sourcePathOverride`"),
        "and tell the user to remove it: {msg}"
    );
    assert!(
        !msg.contains("set `sourcePathStrategy: PvcNamespacedName` on that source"),
        "the strategy remedy is inert while an override is set: {msg}"
    );

    // A collision with NO override still gets the strategy remedy, unchanged.
    let strategy_policy: crate::SnapshotPolicy = serde_json::from_value(serde_json::json!({
        "apiVersion": "kopiur.home-operations.com/v1alpha1",
        "kind": "SnapshotPolicy",
        "metadata": { "name": "pg", "namespace": "apps" },
        "spec": {
            "repository": { "name": "r" },
            "groupBy": "None",
            "sources": [{
                "pvcSelector": { "labelSelector": { "matchLabels": { "app": "pg" } } },
                "sourcePathStrategy": "PvcName",
            }],
        },
    }))
    .expect("typed policy");
    let cross_ns = std::collections::BTreeMap::from([(
        0usize,
        vec![
            PvcTargetRef {
                namespace: "a".into(),
                name: "data".into(),
            },
            PvcTargetRef {
                namespace: "b".into(),
                name: "data".into(),
            },
        ],
    )]);
    let msg = expand_sources(&strategy_policy, "pg-1", &cross_ns)
        .expect_err("two same-named PVCs on PvcName collide")
        .to_string();
    assert!(
        msg.contains("set `sourcePathStrategy: PvcNamespacedName` on that source"),
        "a strategy-derived collision keeps the strategy remedy: {msg}"
    );
    assert!(!msg.contains("sourcePathOverride"), "{msg}");
}

#[test]
fn flipping_source_path_strategy_forks_a_selector_source() {
    // A `PvcName` -> `PvcNamespacedName` flip rewrites EVERY matched PVC's kopia
    // path at once (`/pvc/x` -> `/pvc/ns/x`), re-identifying the source and
    // orphaning every manifest it has taken. That is exactly what
    // IdentityWouldFork exists to catch, and the guard did not cover it while
    // the selector was unimplemented (#346).
    let old: SnapshotPolicySpec = crate::testutil::from_yaml(
        "repository: { kind: Repository, name: r }\n\
         groupBy: None\n\
         sources: [ { pvcSelector: { labelSelector: { matchLabels: { app: pg } } } } ]\n",
    );
    let new: SnapshotPolicySpec = crate::testutil::from_yaml(
        "repository: { kind: Repository, name: r }\n\
         groupBy: None\n\
         sources: [ { pvcSelector: { labelSelector: { matchLabels: { app: pg } } }, \
                      sourcePathStrategy: PvcNamespacedName } ]\n",
    );
    let err = crate::validate::identity::detect_source_path_fork(&old, &new, true, false)
        .expect("a strategy flip must fork");
    let msg = err.to_string();
    assert!(msg.contains("/pvc/<name>"), "{msg}");
    assert!(msg.contains("/pvc/<namespace>/<name>"), "{msg}");

    // No history, or an explicit acknowledgement, still lets it through.
    assert!(crate::validate::identity::detect_source_path_fork(&old, &new, false, false).is_none());
    assert!(crate::validate::identity::detect_source_path_fork(&old, &new, true, true).is_none());
    // And an unchanged strategy is not a fork.
    assert!(crate::validate::identity::detect_source_path_fork(&old, &old, true, false).is_none());
}

#[test]
fn staging_unknown_access_mode_rejected_via_backup_config() {
    // The legacy-decode `Unknown` value is rejected by the SHARED validator, so the
    // webhook (admission) and controller (defensive) both refuse it identically.
    let spec: SnapshotPolicySpec = crate::testutil::from_yaml(
        "repository: { kind: Repository, name: r }\n\
         sources: [ { pvc: { name: data } } ]\n\
         staging: { accessModes: [ReadWriteOnze] }\n",
    );
    let errs = validate_backup_config(&spec);
    let msg = errs
        .iter()
        .map(|e| e.to_string())
        .collect::<Vec<_>>()
        .join("\n");
    assert!(msg.contains("ReadWriteOnze"), "{msg}");
}
