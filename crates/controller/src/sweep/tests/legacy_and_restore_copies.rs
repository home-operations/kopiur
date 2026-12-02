use super::*;

#[test]
fn legacy_creds_source_job_parses_only_the_projected_shape() {
    assert_eq!(
        legacy_creds_source_job("app-q-1751831000-creds-0"),
        Some("app-q-1751831000")
    );
    assert_eq!(legacy_creds_source_job("a-creds-12"), Some("a"));
    assert_eq!(legacy_creds_source_job("foo-creds"), None);
    assert_eq!(legacy_creds_source_job("foo-creds-x"), None);
    assert_eq!(legacy_creds_source_job("foo-creds-"), None);
    assert_eq!(legacy_creds_source_job("-creds-0"), None);
    assert_eq!(legacy_creds_source_job("foocreds-0"), None);
}

#[test]
fn aged_legacy_creds_copy_is_selected() {
    let secrets = vec![legacy_secret("media", "app-q-1751831000-creds-0", 2 * HOUR)];
    let picked = legacy_creds_candidates(&secrets, &HashSet::new(), HOUR, NOW);
    assert_eq!(secret_names(&picked), vec!["app-q-1751831000-creds-0"]);
}

#[test]
fn marker_labeled_copy_is_never_selected_by_the_legacy_kernel() {
    // The scope marker routes a STABLE copy to the OTHER kernel — it does not
    // mean "never reaped" (it did before #240). The legacy kernel must not touch
    // one, because it has no way to tell a live consumer from a dead one: a
    // stable copy's creationTimestamp never resets on re-apply, so min-age is no
    // shield for it.
    let s = stable_secret("media", "app-maint-creds-0", "uid-1", 2 * HOUR);
    assert!(legacy_creds_candidates(&[s], &HashSet::new(), HOUR, NOW).is_empty());
}

// --- stable copies of idle Restores (#812) ---------------------------------

fn restore_secret(name: &str, owner_uid: &str, age_secs: i64) -> SecretMeta {
    let mut s = stable_secret("media", name, owner_uid, age_secs);
    s.metadata.owner_references = Some(vec![owner_ref("Restore", owner_uid, kopiur_api::GROUP)]);
    s
}

fn restore_with(target: serde_json::Value, status: serde_json::Value) -> Restore {
    serde_json::from_value(serde_json::json!({
        "apiVersion": "kopiur.home-operations.com/v1alpha1",
        "kind": "Restore",
        "metadata": { "name": "app", "namespace": "media", "uid": "uid-r" },
        "spec": { "source": { "snapshotRef": { "name": "b" } }, "target": target },
        "status": status,
    }))
    .expect("a Restore decodes the cluster's way")
}

#[test]
fn copy_of_an_idle_restore_is_reaped_once_no_job_can_load_it() {
    let s = restore_secret("app-restore-creds-0", "uid-r", 2 * HOUR);
    let picked = idle_restore_creds_candidates(
        std::slice::from_ref(&s),
        &uids(&["uid-r"]),
        &HashSet::new(),
        HOUR,
        NOW,
    );
    assert_eq!(secret_names(&picked), vec!["app-restore-creds-0"]);
}

#[test]
fn copy_of_a_restore_is_spared_while_busy_in_use_or_fresh() {
    let s = restore_secret("app-restore-creds-0", "uid-r", 2 * HOUR);
    let idle = uids(&["uid-r"]);
    // The owner is not idle (or the Restore list did not include it).
    assert!(
        idle_restore_creds_candidates(
            std::slice::from_ref(&s),
            &HashSet::new(),
            &HashSet::new(),
            HOUR,
            NOW
        )
        .is_empty()
    );
    // A Job that can still start a pod loads it.
    let in_use: HashSet<(String, String)> =
        [("media".to_string(), "app-restore-creds-0".to_string())].into();
    assert!(
        idle_restore_creds_candidates(std::slice::from_ref(&s), &idle, &in_use, HOUR, NOW)
            .is_empty()
    );
    // Projected moments ago: its Job may not be in the Job list yet. The floor
    // holds even when the operator configures a zero min-age.
    let fresh = restore_secret("app-restore-creds-0", "uid-r", 60);
    assert!(idle_restore_creds_candidates(&[fresh], &idle, &HashSet::new(), 0, NOW).is_empty());
}

#[test]
fn the_two_stable_kernels_never_select_each_others_copies() {
    let snap = stable_secret("media", "app-20260712-creds-0", "uid-1", 2 * HOUR);
    let rest = restore_secret("app-restore-creds-0", "uid-1", 2 * HOUR);
    let both = [snap, rest];
    let owners = uids(&["uid-1"]);
    assert_eq!(
        secret_names(&terminal_creds_candidates(
            &both,
            &owners,
            &HashSet::new(),
            HOUR,
            NOW
        )),
        vec!["app-20260712-creds-0"]
    );
    assert_eq!(
        secret_names(&idle_restore_creds_candidates(
            &both,
            &owners,
            &HashSet::new(),
            HOUR,
            NOW
        )),
        vec!["app-restore-creds-0"]
    );
}

#[test]
fn creds_owner_kind_requires_a_controlling_owner_of_our_group() {
    let ours = |kind: &str| owner_ref(kind, "u", kopiur_api::GROUP);
    assert_eq!(
        CredsOwnerKind::from_owner(&ours("Snapshot")),
        Some(CredsOwnerKind::Snapshot)
    );
    assert_eq!(
        CredsOwnerKind::from_owner(&ours("Restore")),
        Some(CredsOwnerKind::Restore)
    );
    for long_lived in ["Maintenance", "SnapshotPolicy", "Job"] {
        assert_eq!(
            CredsOwnerKind::from_owner(&ours(long_lived)),
            None,
            "{long_lived}"
        );
    }
    assert_eq!(
        CredsOwnerKind::from_owner(&owner_ref("Restore", "u", "velero.io")),
        None
    );
    let mut not_controller = ours("Restore");
    not_controller.controller = Some(false);
    assert_eq!(CredsOwnerKind::from_owner(&not_controller), None);
}

#[test]
fn a_direct_restore_is_idle_only_when_terminal() {
    let pvc_ref = || serde_json::json!({ "pvcRef": { "name": "data" } });
    for (phase, idle) in [
        ("Completed", true),
        ("Failed", true),
        ("Pending", false),
        ("Resolving", false),
        ("Restoring", false),
        // A phase this build cannot read never admits a reap.
        ("SomethingNewer", false),
    ] {
        let r = restore_with(pvc_ref(), serde_json::json!({ "phase": phase }));
        assert_eq!(restore_is_idle(&r), idle, "{phase}");
    }
    // No status yet: it has not run, and is about to.
    assert!(!restore_is_idle(&restore_with(
        pvc_ref(),
        serde_json::json!({})
    )));
}

#[test]
fn a_populator_restore_is_idle_when_every_claim_is_settled() {
    let populator = || serde_json::json!({ "populator": {} });
    let claims = |phases: &[&str]| {
        let map: serde_json::Map<String, serde_json::Value> = phases
            .iter()
            .enumerate()
            .map(|(i, p)| (format!("pvc-{i}"), serde_json::json!({ "phase": p })))
            .collect();
        serde_json::json!({ "phase": "Completed", "claims": map })
    };
    // No claims at all (parked, never claimed) is idle.
    assert!(restore_is_idle(&restore_with(
        populator(),
        serde_json::json!({})
    )));
    assert!(restore_is_idle(&restore_with(
        populator(),
        claims(&["Populated", "AlreadyBound", "Failed"])
    )));
    for busy in ["Pending", "Populating", "Rebinding", "SomethingNewer"] {
        // The Restore-level phase is ignored for a populator: one busy claim
        // is enough, whatever the aggregate says.
        let r = restore_with(populator(), claims(&["Populated", busy]));
        assert!(!restore_is_idle(&r), "{busy}");
    }
}

#[test]
fn young_legacy_copy_is_skipped_until_min_age() {
    let s = legacy_secret("media", "app-creds-0", HOUR - 1);
    assert!(legacy_creds_candidates(&[s], &HashSet::new(), HOUR, NOW).is_empty());
}

#[test]
fn non_projected_secrets_are_never_selected() {
    // Unmanaged (defense in depth against an unfiltered list).
    let mut unmanaged = legacy_secret("media", "user-creds-0", 2 * HOUR);
    unmanaged
        .metadata
        .labels
        .as_mut()
        .unwrap()
        .remove(MANAGED_BY_LABEL);
    // Managed but a different component (e.g. the kopia-UI mirror).
    let mut other_component = legacy_secret("media", "srv-kopia-ui-repo-creds-0", 2 * HOUR);
    other_component
        .metadata
        .labels
        .as_mut()
        .unwrap()
        .insert(COMPONENT_LABEL.to_string(), "kopia-server".to_string());
    // No projected-from annotation: not a projected copy at all.
    let mut unannotated = legacy_secret("media", "app-creds-0", 2 * HOUR);
    unannotated.metadata.annotations = None;
    // Name not matching the `-creds-<digits>` shape.
    let odd_name = legacy_secret("media", "app-creds-final", 2 * HOUR);
    let secrets = vec![unmanaged, other_component, unannotated, odd_name];
    assert!(legacy_creds_candidates(&secrets, &HashSet::new(), HOUR, NOW).is_empty());
}
