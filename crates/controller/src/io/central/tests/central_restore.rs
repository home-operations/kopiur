use super::*;

fn restore_status(pin: Option<&str>) -> kopiur_api::RestoreStatus {
    kopiur_api::RestoreStatus {
        execution: pin.map(|ns| kopiur_api::RestoreExecutionStatus {
            namespace: ns.to_string(),
        }),
        ..Default::default()
    }
}

#[test]
fn a_restore_site_is_central_only_when_its_status_pins_a_namespace() {
    assert_eq!(RestoreSite::pinned(None), RestoreSite::InNamespace);
    assert_eq!(
        RestoreSite::pinned(Some(&restore_status(None))),
        RestoreSite::InNamespace
    );
    let central = RestoreSite::pinned(Some(&restore_status(Some("kopiur-system"))));
    assert_eq!(
        central,
        RestoreSite::Central {
            namespace: "kopiur-system".into()
        }
    );
    // The Restore's own namespace is where its claims are; the pin is where
    // the prime PVCs and mover Jobs are.
    assert_eq!(central.namespace("billing"), "kopiur-system");
    assert_eq!(RestoreSite::InNamespace.namespace("billing"), "billing");
}

#[test]
fn a_populator_restore_goes_central_only_before_it_creates_anything_in_namespace() {
    use ExecutionMode::{Central, InNamespace};
    let pinned = RestoreSite::Central {
        namespace: "kopiur-system".into(),
    };
    assert!(restore_wants_central(
        &RestoreSite::InNamespace,
        Central,
        false
    ));
    // A prime PVC or mover Job already stands beside the claims: the
    // repository was switched afterwards, and moving would strand them.
    assert!(!restore_wants_central(
        &RestoreSite::InNamespace,
        Central,
        true
    ));
    assert!(!restore_wants_central(
        &RestoreSite::InNamespace,
        InNamespace,
        false
    ));
    // A pinned restore stays central after the repository drops `execution`.
    assert!(restore_wants_central(&pinned, InNamespace, false));
    assert!(restore_wants_central(&pinned, Central, true));
}

/// Backup and restore movers of every namespace share the operator
/// namespace. Each run owns only what carries ITS mark, and an in-namespace
/// run owns nothing that carries any central mark.
#[test]
fn central_restore_objects_are_foreign_to_every_other_run() {
    let central = RestoreSite::Central {
        namespace: "kopiur-system".into(),
    };
    let mut restore_obj = ObjectMeta {
        owner_references: Some(vec![owner("restore-uid-1")]),
        ..Default::default()
    };
    mark_central_restore(&mut restore_obj, "billing", "restore-pg", "restore-uid-1");
    // A cross-namespace owner reference would get it garbage collected.
    assert_eq!(restore_obj.owner_references, None);
    assert_eq!(
        restore_obj.annotations.as_ref().unwrap()[CENTRAL_RESTORE_ANNOTATION],
        "billing/restore-pg"
    );
    assert!(has_central_mark(&restore_obj));

    assert!(!central.is_foreign(&restore_obj, "restore-uid-1"));
    assert!(central.is_foreign(&restore_obj, "restore-uid-2"));
    // An in-namespace restore, and an in-namespace or central BACKUP, that
    // happen to derive the same name.
    assert!(RestoreSite::InNamespace.is_foreign(&restore_obj, "restore-uid-1"));
    assert!(MoverSite::InNamespace.is_foreign(&restore_obj, "restore-uid-1"));
    let backup_site = MoverSite::Central(CentralSite {
        namespace: "kopiur-system".into(),
        job_name: "j".into(),
    });
    assert!(backup_site.is_foreign(&restore_obj, "restore-uid-1"));

    // And the reverse: a central backup's object is not a restore's.
    let mut backup_obj = ObjectMeta::default();
    mark_central(&mut backup_obj, "billing", "nightly", "snap-uid-1");
    assert!(central.is_foreign(&backup_obj, "snap-uid-1"));
    assert!(RestoreSite::InNamespace.is_foreign(&backup_obj, "snap-uid-1"));

    // An unmarked object belongs to an in-namespace run only.
    let plain = ObjectMeta::default();
    assert!(!RestoreSite::InNamespace.is_foreign(&plain, "restore-uid-1"));
    assert!(central.is_foreign(&plain, "restore-uid-1"));
}
