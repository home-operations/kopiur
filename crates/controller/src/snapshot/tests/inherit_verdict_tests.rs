// --- inherit_verdict: what `inheritSecurityContextFrom` actually achieved. ---
//
// Pure, so every arm is exercised without a cluster. The property that matters most is that
// EVERY requested-inherit path yields a verdict — including the healthy one. An arm that
// returned `None` on success would make the condition write-once-and-stick: a user who fixed
// their recipe would keep a stale `InheritOverridden` forever.

use super::*;
use crate::io::InheritOutcome;
use k8s_openapi::api::core::v1::{PodSecurityContext, SecurityContext};
use kopiur_api::common::{MoverDefaults, MoverSpec, ResolvedMover, resolve_mover};

/// A `ResolvedMover` whose effective uid is `uid` (container-level).
fn resolved_with_uid(uid: Option<i64>) -> ResolvedMover {
    let sc = uid.map(|u| SecurityContext {
        run_as_user: Some(u),
        ..Default::default()
    });
    resolve_mover(None, sc.as_ref(), None, None, None, None)
}

fn inherited(uid: Option<i64>, pins_identity: bool) -> InheritOutcome {
    InheritOutcome::Inherited {
        pod: "app-7c9d8f5b6".into(),
        container: Some("app".into()),
        uid,
        pins_identity,
    }
}

#[test]
fn no_inheritance_requested_yields_no_condition_at_all() {
    assert!(
        inherit_verdict(
            &InheritOutcome::NotRequested,
            &resolved_with_uid(None),
            None
        )
        .is_none(),
        "the condition must not appear on recipes that never asked to inherit"
    );
}

#[test]
fn restore_only_snapshot_outcome_is_defensively_ignored_on_backups() {
    // `InheritedFromSnapshot` is restore-only (the variant is admission-rejected
    // on SnapshotPolicy and the backup reconciler passes no recorded source), so
    // the backup verdict must not invent a condition for it — the restore
    // reconciler owns that reporting.
    assert!(
        inherit_verdict(
            &InheritOutcome::InheritedFromSnapshot {
                snapshot: "app/pg-b1".into(),
                uid: Some(3001),
                src: kopiur_api::recorded::RecordedSrc::Inherited,
            },
            &resolved_with_uid(Some(3001)),
            None
        )
        .is_none(),
        "a backup must never report the restore-only recorded-inherit outcome"
    );
}

#[test]
fn a_working_inherit_reports_positively_so_a_stale_warning_clears() {
    // THE STICKY-CONDITION GUARD. If this arm returned None, a user who fixed an
    // InheritOverridden recipe would keep the stale False forever — nothing would flip it.
    let v = inherit_verdict(
        &inherited(Some(1000), true),
        &resolved_with_uid(Some(1000)),
        None,
    )
    .expect("a resolved inherit must still produce a verdict");
    assert!(
        v.ok,
        "inheritance resolved and stuck — this is the healthy state"
    );
    assert_eq!(v.reason, INHERIT_APPLIED_REASON);
    assert!(
        v.message.contains("app-7c9d8f5b6") && v.message.contains("uid 1000"),
        "the positive verdict should name the pod and the identity: {}",
        v.message
    );
}

#[test]
fn groups_only_inherit_is_healthy_not_a_warning() {
    // No UID, but the workload contributed a group — the mover reads 0640 data through the
    // group bit. Legitimate; warning here would flag a working setup.
    let v = inherit_verdict(&inherited(None, true), &resolved_with_uid(None), None).unwrap();
    assert!(v.ok);
    assert_eq!(v.reason, INHERIT_APPLIED_REASON);
}

#[test]
fn inherit_that_pinned_nothing_warns_and_names_the_real_identity() {
    let v = inherit_verdict(&inherited(None, false), &resolved_with_uid(None), None).unwrap();
    assert!(!v.ok);
    assert_eq!(v.reason, INHERIT_PINNED_NO_UID_REASON);
    assert!(
        v.message.contains("its own image's uid 65532"),
        "with no layer pinning a UID the mover really does run as 65532: {}",
        v.message
    );
}

#[test]
fn pinned_nothing_does_not_claim_65532_when_moverdefaults_supplied_a_uid() {
    // The message used to hardcode "runs as its own image's UID 65532". If moverDefaults
    // pins a UID, the mover runs as THAT — saying 65532 would be a plain lie in the very
    // message meant to explain the problem.
    let defaults = MoverDefaults {
        security_context: Some(SecurityContext {
            run_as_user: Some(2000),
            ..Default::default()
        }),
        ..Default::default()
    };
    let resolved = resolve_mover(Some(&defaults), None, None, None, None, None);
    let v = inherit_verdict(&inherited(None, false), &resolved, None).unwrap();
    assert!(!v.ok);
    assert!(
        v.message.contains("uid 2000") && !v.message.contains("65532"),
        "must name the uid the mover actually runs as: {}",
        v.message
    );
}

#[test]
fn an_overridden_inherit_names_the_recipe_when_the_recipe_won() {
    let explicit = MoverSpec {
        security_context: Some(SecurityContext {
            run_as_user: Some(1000),
            ..Default::default()
        }),
        ..Default::default()
    };
    let v = inherit_verdict(
        &inherited(Some(2500), true),
        &resolved_with_uid(Some(1000)),
        Some(&explicit),
    )
    .unwrap();
    assert!(!v.ok);
    assert_eq!(v.reason, INHERIT_OVERRIDDEN_REASON);
    assert!(
        v.message
            .contains("this recipe's explicit mover.securityContext.runAsUser")
            && v.message.contains("Remove mover.securityContext.runAsUser"),
        "{}",
        v.message
    );
}

#[test]
fn moverdefaults_cannot_displace_an_inherited_uid_so_the_verdict_is_healthy() {
    // The matter-server regression, through the REAL fold pipeline: the workload
    // pins uid 2500 at the POD level, moverDefaults pins 1000 at the container
    // level. Pre-fix the moverDefaults value shadowed the inherited one across
    // dimensions and this reported InheritOverridden blaming moverDefaults "by
    // design"; post-fix the inherited identity wins every layer and the verdict is
    // the healthy InheritApplied. (This is also why the moverDefaults message
    // branch was deleted: the state it described is unrepresentable now.)
    let defaults = MoverDefaults {
        security_context: Some(SecurityContext {
            run_as_user: Some(1000),
            ..Default::default()
        }),
        ..Default::default()
    };
    let inherited_psc = PodSecurityContext {
        run_as_user: Some(2500),
        ..Default::default()
    };
    // What resolve_mover_security_contexts produces: inherited ⊂ explicit(unset).
    let (recipe_sc, recipe_psc) =
        kopiur_api::common::merge_context_pair(None, Some(&inherited_psc), None, None);
    let resolved = resolve_mover(
        Some(&defaults),
        recipe_sc.as_ref(),
        recipe_psc.as_ref(),
        None,
        None,
        None,
    );
    let v = inherit_verdict(&inherited(Some(2500), true), &resolved, None).unwrap();
    assert!(v.ok, "the inherited uid won every layer: {}", v.message);
    assert!(v.message.contains("uid 2500"), "{}", v.message);
}

#[test]
fn an_overridden_inherit_names_the_pod_level_field_when_that_is_what_won() {
    // The recipe can displace the inherited uid from either dimension; the remedy
    // must name the field the user actually wrote.
    let explicit = MoverSpec {
        pod_security_context: Some(PodSecurityContext {
            run_as_user: Some(1000),
            ..Default::default()
        }),
        ..Default::default()
    };
    let inherited_sc = SecurityContext {
        run_as_user: Some(2500),
        ..Default::default()
    };
    let (recipe_sc, recipe_psc) = kopiur_api::common::merge_context_pair(
        Some(&inherited_sc),
        None,
        explicit.security_context.as_ref(),
        explicit.pod_security_context.as_ref(),
    );
    let resolved = resolve_mover(
        None,
        recipe_sc.as_ref(),
        recipe_psc.as_ref(),
        None,
        None,
        None,
    );
    let v = inherit_verdict(&inherited(Some(2500), true), &resolved, Some(&explicit)).unwrap();
    assert!(!v.ok);
    assert_eq!(v.reason, INHERIT_OVERRIDDEN_REASON);
    assert!(
        v.message.contains("mover.podSecurityContext.runAsUser"),
        "must name the pod-level field that actually won: {}",
        v.message
    );
}

#[test]
fn a_fallback_names_the_identity_it_stood_in_with() {
    let v = inherit_verdict(
        &InheritOutcome::Fallback {
            reason: "no running workload pod mounts the backup source PVC `data`".into(),
        },
        &resolved_with_uid(Some(1000)),
        None,
    )
    .unwrap();
    assert!(!v.ok);
    assert_eq!(v.reason, INHERIT_FALLBACK_REASON);
    assert!(v.message.contains("uid 1000") && v.message.contains("not tracking the workload"));
}
