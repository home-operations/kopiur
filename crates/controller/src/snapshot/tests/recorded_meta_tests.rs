// --- recorded_meta: the kopiur-meta value stamped on every produced run -----

use super::*;
use crate::io::InheritOutcome;
use k8s_openapi::api::core::v1::{PodSecurityContext, SecurityContext};
use kopiur_api::common::{MOVER_NONROOT_ID, MoverDefaults, MoverSpec, resolve_mover};
use kopiur_api::{KOPIUR_META_SCHEMA_V1, RecordedSrc};

fn inherited(uid: Option<i64>, pins_identity: bool) -> InheritOutcome {
    InheritOutcome::Inherited {
        pod: "app-0".into(),
        container: Some("app".into()),
        uid,
        pins_identity,
    }
}

fn sc_uid(uid: i64) -> SecurityContext {
    SecurityContext {
        run_as_user: Some(uid),
        ..Default::default()
    }
}

#[test]
fn inherited_won_records_src_inherited() {
    // The workload pinned 1000 and the merge kept it.
    let resolved = resolve_mover(None, Some(&sc_uid(1000)), None, None, None, None);
    let meta = recorded_meta(&resolved, &inherited(Some(1000), true), None);
    assert_eq!(meta.schema, KOPIUR_META_SCHEMA_V1);
    assert_eq!(meta.src, RecordedSrc::Inherited);
    assert_eq!(meta.uid, Some(1000));
    assert_eq!(meta.fs_group, Some(MOVER_NONROOT_ID), "hardened fsGroup");
}

#[test]
fn restore_only_snapshot_outcome_never_records_src_inherited() {
    // Defensive classification of the restore-only `InheritedFromSnapshot`
    // outcome (unreachable from a backup — validators): replaying a recorded
    // identity is NOT reading the live workload, so even if it ever reached a
    // backup's recorder it must not claim `src: inherited`.
    let resolved = resolve_mover(None, Some(&sc_uid(3001)), None, None, None, None);
    let meta = recorded_meta(
        &resolved,
        &InheritOutcome::InheritedFromSnapshot {
            snapshot: "app/pg-b1".into(),
            uid: Some(3001),
            src: RecordedSrc::Inherited,
        },
        None,
    );
    assert_ne!(meta.src, RecordedSrc::Inherited);
    assert_eq!(
        meta.src,
        RecordedSrc::Defaults,
        "no explicit context either"
    );
}

#[test]
fn explicit_displacing_an_inherited_uid_records_src_explicit() {
    // The workload pinned 0 but the recipe's explicit context won with 3001.
    let mover = MoverSpec {
        security_context: Some(sc_uid(3001)),
        ..Default::default()
    };
    let resolved = resolve_mover(None, Some(&sc_uid(3001)), None, None, None, None);
    let meta = recorded_meta(&resolved, &inherited(Some(0), true), Some(&mover));
    assert_eq!(meta.src, RecordedSrc::Explicit);
    assert_eq!(meta.uid, Some(3001));
}

#[test]
fn fallback_on_an_explicit_pod_level_uid_records_src_explicit() {
    // Inheritance failed; the run proceeded on the recipe's explicit
    // POD-level uid (the promotion carries it to the effective identity).
    let psc = PodSecurityContext {
        run_as_user: Some(2000),
        ..Default::default()
    };
    let mover = MoverSpec {
        pod_security_context: Some(psc.clone()),
        ..Default::default()
    };
    let resolved = resolve_mover(None, None, Some(&psc), None, None, None);
    let meta = recorded_meta(
        &resolved,
        &InheritOutcome::Fallback {
            reason: "no pod matches".into(),
        },
        Some(&mover),
    );
    assert_eq!(meta.src, RecordedSrc::Explicit);
    assert_eq!(meta.uid, Some(2000));
}

/// #552 follow-up: `privilegedMode: true` never picks a UID. With no pinned UID the
/// backup runs as the image's non-root user, so the recorded identity stays absent /
/// `src: defaults` — never a `uid: 0, src: explicit` a later
/// `inheritSecurityContextFrom: {snapshot: {}}` restore would replay as root.
#[test]
fn privileged_mode_without_a_uid_records_no_uid_src_defaults() {
    let mover = MoverSpec {
        privileged_mode: Some(true),
        ..Default::default()
    };
    let resolved = resolve_mover(None, None, None, None, None, None)
        .with_privileged_mode(Some(true), kopiur_api::common::MoverOperation::Backup);
    let meta = recorded_meta(&resolved, &InheritOutcome::NotRequested, Some(&mover));
    assert_eq!(meta.uid, None);
    assert_eq!(meta.src, RecordedSrc::Defaults);
}

/// The other half: a recipe that pins `runAsUser: 0` itself and sets `privilegedMode`
/// records uid 0 attributed to the recipe, as any explicit UID would.
#[test]
fn privileged_mode_with_explicit_root_records_uid_zero_src_explicit() {
    let mover = MoverSpec {
        security_context: Some(sc_uid(0)),
        privileged_mode: Some(true),
        ..Default::default()
    };
    let resolved = resolve_mover(None, Some(&sc_uid(0)), None, None, None, None)
        .with_privileged_mode(Some(true), kopiur_api::common::MoverOperation::Backup);
    let meta = recorded_meta(&resolved, &InheritOutcome::NotRequested, Some(&mover));
    assert_eq!(meta.uid, Some(0));
    assert_eq!(meta.src, RecordedSrc::Explicit);
}

#[test]
fn moverdefaults_pinned_uid_records_src_defaults() {
    let defaults = MoverDefaults {
        security_context: Some(sc_uid(2000)),
        ..Default::default()
    };
    let resolved = resolve_mover(Some(&defaults), None, None, None, None, None);
    let meta = recorded_meta(&resolved, &InheritOutcome::NotRequested, None);
    assert_eq!(meta.src, RecordedSrc::Defaults);
    assert_eq!(meta.uid, Some(2000));
}

#[test]
fn nothing_pinned_records_absent_uid_and_src_defaults() {
    // Absent uid = image-determined, recorded honestly (never baked to 65532).
    let resolved = resolve_mover(None, None, None, None, None, None);
    let meta = recorded_meta(&resolved, &InheritOutcome::NotRequested, None);
    assert_eq!(meta.src, RecordedSrc::Defaults);
    assert_eq!(meta.uid, None);
    assert_eq!(meta.gid, None);
    assert_eq!(meta.fs_group, Some(MOVER_NONROOT_ID));
}

#[test]
fn inherit_that_pinned_nothing_over_moverdefaults_records_src_defaults() {
    // pins_identity: false — inheriting was a no-op; moverDefaults' uid is
    // what the mover ran as, and claiming `inherited` would be a lie.
    let defaults = MoverDefaults {
        security_context: Some(sc_uid(2000)),
        ..Default::default()
    };
    let resolved = resolve_mover(Some(&defaults), None, None, None, None, None);
    let meta = recorded_meta(&resolved, &inherited(None, false), None);
    assert_eq!(meta.src, RecordedSrc::Defaults);
    assert_eq!(meta.uid, Some(2000));
}

#[test]
fn gid_records_the_effective_run_as_group() {
    let sc = SecurityContext {
        run_as_user: Some(3001),
        run_as_group: Some(3002),
        ..Default::default()
    };
    let mover = MoverSpec {
        security_context: Some(sc.clone()),
        ..Default::default()
    };
    let resolved = resolve_mover(None, Some(&sc), None, None, None, None);
    let meta = recorded_meta(&resolved, &InheritOutcome::NotRequested, Some(&mover));
    assert_eq!(meta.src, RecordedSrc::Explicit);
    assert_eq!(meta.gid, Some(3002));
}
