//! #871: the policy's per-cell run-outcome fold, its readiness reduction, the
//! `LastRunSucceeded` / opt-in `Ready` wiring, and the failed-manual prune
//! guard.

use super::*;
use crate::run_outcome::{RunHealth, TriggerGate, fold_readiness};
use crate::snapshot_policy::prune_guard::policy_cells_folded_through;
use crate::snapshot_policy::run_outcome::*;
use k8s_openapi::apimachinery::pkg::apis::meta::v1::Condition;
use kopiur_api::common::{CountedRuns, ReadinessMode, RunVerdict};
use kopiur_api::consts::{LAST_RUN_SUCCEEDED_CONDITION, TRIGGER_TOKEN_ANNOTATION};
use kopiur_api::snapshot::{PvcTargetRef, SnapshotSourceRef, SnapshotSourceTarget};
use kopiur_api::snapshot_policy::CellOutcome;

pub(super) fn t(h: u32) -> DateTime<Utc> {
    Utc.with_ymd_and_hms(2026, 11, 1, h, 0, 0).unwrap()
}

/// A policy the way the apiserver hands one over (JSON → typed).
pub(super) fn policy_with(
    sources: serde_json::Value,
    readiness: serde_json::Value,
    status: serde_json::Value,
) -> SnapshotPolicy {
    serde_json::from_value(serde_json::json!({
        "apiVersion": "kopiur.home-operations.com/v1alpha1",
        "kind": "SnapshotPolicy",
        "metadata": { "name": "pg", "namespace": "ns", "generation": 2 },
        "spec": {
            "repository": { "name": "r" },
            "sources": sources,
            "readiness": readiness,
        },
        "status": status,
    }))
    .expect("typed SnapshotPolicy")
}

pub(super) fn single_policy() -> SnapshotPolicy {
    policy_with(
        serde_json::json!([{ "pvc": { "name": "data" } }]),
        serde_json::Value::Null,
        serde_json::Value::Null,
    )
}

pub(super) fn selector_policy() -> SnapshotPolicy {
    policy_with(
        serde_json::json!([{
            "pvcSelector": { "labelSelector": { "matchLabels": { "app": "web" } } },
        }]),
        serde_json::Value::Null,
        serde_json::Value::Null,
    )
}

/// A terminal child of `pg` in `phase`, minted with `origin`.
pub(super) fn run(
    name: &str,
    phase: SnapshotPhase,
    origin: Origin,
    end: DateTime<Utc>,
) -> Snapshot {
    let mut b = succeeded_backup(name, end);
    b.metadata.namespace = Some("ns".into());
    let st = b.status.as_mut().unwrap();
    if phase == SnapshotPhase::Failed {
        st.snapshot = None;
    }
    st.phase = Some(phase);
    st.origin = Some(origin);
    b
}

pub(super) fn failed(name: &str, end: DateTime<Utc>) -> Snapshot {
    run(name, SnapshotPhase::Failed, Origin::Scheduled, end)
}

pub(super) fn ok(name: &str, end: DateTime<Utc>) -> Snapshot {
    run(name, SnapshotPhase::Succeeded, Origin::Scheduled, end)
}

/// Pin a fan-out child onto PVC `pvc` (selector source 0).
pub(super) fn on_pvc(mut b: Snapshot, pvc: &str) -> Snapshot {
    b.spec.source = Some(SnapshotSourceRef {
        source_index: 0,
        target: SnapshotSourceTarget::Pvc(PvcTargetRef {
            namespace: "ns".into(),
            name: pvc.into(),
        }),
        group: None,
    });
    b
}

pub(super) fn pvc_key(pvc: &str) -> String {
    format!(
        "#{}",
        crate::verification::member_tag(&format!("/pvc/{pvc}"))
    )
}

pub(super) fn keys(ks: &[&str]) -> BTreeSet<String> {
    ks.iter().map(|k| k.to_string()).collect()
}

pub(super) fn cell(
    key: &str,
    verdict: RunVerdict,
    at: DateTime<Utc>,
    streak: u32,
    snap: &str,
) -> CellOutcome {
    CellOutcome {
        key: key.into(),
        last_terminal_at: at.to_rfc3339(),
        verdict,
        consecutive_failures: streak,
        snapshot: snap.into(),
    }
}

#[test]
fn cell_key_single_repo_is_empty() {
    assert_eq!(cell_key_of(&single_policy(), &ok("a", t(1))), "");
    let fanned = on_pvc(ok("b", t(1)), "web-a");
    assert_eq!(cell_key_of(&selector_policy(), &fanned), pvc_key("web-a"));
}

#[test]
fn ad_hoc_manual_counts_under_all_not_under_scheduled_and_triggered() {
    let ad_hoc = run("m", SnapshotPhase::Failed, Origin::Manual, t(1));
    assert!(counts(&ad_hoc, CountedRuns::All));
    assert!(!counts(&ad_hoc, CountedRuns::ScheduledAndTriggered));
    let mut triggered = ad_hoc.clone();
    triggered.metadata.annotations = Some(BTreeMap::from([(
        TRIGGER_TOKEN_ANNOTATION.to_string(),
        "abc".to_string(),
    )]));
    assert!(counts(&triggered, CountedRuns::ScheduledAndTriggered));
    assert!(counts(
        &failed("s", t(1)),
        CountedRuns::ScheduledAndTriggered
    ));
}

#[test]
fn discovered_and_replicated_never_count() {
    for origin in [Origin::Discovered, Origin::Adopted, Origin::Replicated] {
        let row = run("x", SnapshotPhase::Succeeded, origin, t(1));
        assert!(!counts(&row, CountedRuns::All), "{origin:?}");
    }
    let deleting = terminating(failed("d", t(1)), false);
    assert!(
        !counts(&deleting, CountedRuns::All),
        "terminating never counts"
    );
}

#[test]
fn later_success_in_same_cell_heals() {
    let p = single_policy();
    let live = keys(&[""]);
    let children = [failed("f1", t(1)), failed("f2", t(2)), ok("s3", t(3))];
    let (cells, changed) = fold_cells(&p, &[], &children[..2], CountedRuns::All, &live);
    assert!(changed);
    assert_eq!(cells[0].verdict, RunVerdict::Failed);
    assert_eq!(cells[0].consecutive_failures, 2, "two failures fold as +2");
    let (healed, changed) = fold_cells(&p, &cells, &children, CountedRuns::All, &live);
    assert!(changed);
    assert_eq!(healed[0].verdict, RunVerdict::Succeeded);
    assert_eq!(healed[0].consecutive_failures, 0);
    assert_eq!(healed[0].snapshot, "s3");
    // Steady state: nothing newer, nothing changes.
    let (again, changed) = fold_cells(&p, &healed, &children, CountedRuns::All, &live);
    assert!(!changed);
    assert_eq!(again, healed);
}

#[test]
fn failure_in_other_cell_not_masked_by_success() {
    let p = selector_policy();
    let live = keys(&[&pvc_key("a"), &pvc_key("b")]);
    let children = [
        on_pvc(failed("a-1", t(1)), "a"),
        on_pvc(ok("b-1", t(2)), "b"),
    ];
    let (cells, _) = fold_cells(&p, &[], &children, CountedRuns::All, &live);
    assert_eq!(cells.len(), 2);
    let health = policy_run_health(&cells);
    assert_eq!(health.verdict, Some(RunVerdict::Failed));
    assert_eq!(health.streak, 1);
    assert!(health.detail.contains("a-1"), "{}", health.detail);
    assert!(!health.detail.contains("b-1"), "{}", health.detail);
}

#[test]
fn pruned_failed_child_does_not_heal() {
    let p = single_policy();
    let prev = [cell("", RunVerdict::Failed, t(2), 1, "f2")];
    // The failed child is gone; an OLDER success is still listed.
    let children = [ok("s1", t(1))];
    let (cells, changed) = fold_cells(&p, &prev, &children, CountedRuns::All, &keys(&[""]));
    assert!(!changed);
    assert_eq!(cells, prev.to_vec());
    assert_eq!(policy_run_health(&cells).verdict, Some(RunVerdict::Failed));
}

#[test]
fn removed_cell_is_dropped() {
    let p = selector_policy();
    let mut prev = [
        cell(&pvc_key("a"), RunVerdict::Succeeded, t(1), 0, "a-1"),
        cell(&pvc_key("gone"), RunVerdict::Failed, t(1), 3, "gone-1"),
    ];
    prev.sort_by(|x, y| x.key.cmp(&y.key));
    let a = prev.iter().find(|c| c.snapshot == "a-1").unwrap().clone();
    let live = keys(&[&pvc_key("a")]);
    let (cells, changed) = fold_cells(&p, &prev, &[], CountedRuns::All, &live);
    assert!(changed);
    assert_eq!(cells, vec![a]);
    assert_eq!(
        policy_run_health(&cells).verdict,
        Some(RunVerdict::Succeeded)
    );
    // An undecided pass (selector matched nothing) prunes nothing.
    let fold = fold_policy_runs(&with_cells(selector_policy(), &prev), &[], None, t(9));
    assert_eq!(fold.cells, prev.to_vec());
    assert_eq!(
        fold.folded_at, None,
        "an undecided pass never stamps foldedAt"
    );
}

#[test]
fn threshold_two_tolerates_one_failure() {
    let p = single_policy();
    let live = keys(&[""]);
    let (one, _) = fold_cells(&p, &[], &[failed("f1", t(1))], CountedRuns::All, &live);
    let health = policy_run_health(&one);
    let gate = |h: &RunHealth| fold_readiness(ReadinessMode::RunOutcome, 2, h, &TriggerGate::Clear);
    assert_eq!(
        gate(&health),
        None,
        "one failure is tolerated at threshold 2"
    );
    let (two, _) = fold_cells(&p, &one, &[failed("f2", t(2))], CountedRuns::All, &live);
    let stalled = gate(&policy_run_health(&two)).expect("the second failure gates");
    assert_eq!(stalled.outcome, io::ReadyOutcome::Stalled);
    assert!(stalled.message.contains("f2"), "{}", stalled.message);
}

pub(super) fn with_cells(mut p: SnapshotPolicy, cells: &[CellOutcome]) -> SnapshotPolicy {
    let st = p.status.get_or_insert_with(Default::default);
    st.run_outcome = Some(kopiur_api::snapshot_policy::PolicyRunOutcome {
        cells: cells.to_vec(),
        folded_at: None,
    });
    p
}

#[test]
fn manual_failed_not_pruned_until_folded() {
    let rows: Vec<Snapshot> = (0..12)
        .map(|i| {
            run(
                &format!("m{i}"),
                SnapshotPhase::Failed,
                Origin::Manual,
                t(i),
            )
        })
        .collect();
    let limit = kopiur_api::consts::effective_failed_jobs_history_limit(None);
    // The (iv) defence cap is put out of reach here so this test isolates the
    // fold guard itself (`cap_bounds_rows_when_policy_fold_stalled` covers it).
    let no_cap = u32::MAX;
    // Nothing recorded yet: nothing over the bound may go.
    let p = single_policy();
    let guard = policy_cells_folded_through(Some(&p), &rows, no_cap);
    assert!(manual_failed_snapshots_to_prune(&rows, limit, &guard).is_empty());
    // The cell recorded through m0 only: m0 goes, m1 waits.
    let p = with_cells(
        single_policy(),
        &[cell("", RunVerdict::Failed, t(0), 1, "m0")],
    );
    let guard = policy_cells_folded_through(Some(&p), &rows, no_cap);
    assert_eq!(
        manual_failed_snapshots_to_prune(&rows, limit, &guard),
        vec!["m0"]
    );
    // Uncounted ad-hoc runs never wait for a fold that will never happen.
    let mut p = single_policy();
    p.spec.readiness = Some(kopiur_api::common::PolicyReadinessSpec {
        counted_runs: CountedRuns::ScheduledAndTriggered,
        ..Default::default()
    });
    let guard = policy_cells_folded_through(Some(&p), &rows, no_cap);
    let mut pruned = manual_failed_snapshots_to_prune(&rows, limit, &guard);
    pruned.sort();
    assert_eq!(pruned, vec!["m0", "m1"]);
}

fn health(verdict: Option<RunVerdict>, streak: u32) -> RunHealth {
    RunHealth {
        verdict,
        streak,
        detail: "1 of 1 cell(s) failed".into(),
    }
}

fn run_readiness<'a>(
    mode: ReadinessMode,
    health: &'a RunHealth,
    trigger: &'a TriggerGate,
) -> PolicyRunReadiness<'a> {
    PolicyRunReadiness {
        readiness: kopiur_api::common::PolicyReadinessSpec {
            mode,
            ..Default::default()
        },
        health,
        trigger,
    }
}

fn find<'a>(conds: &'a [Condition], ty: &str) -> &'a Condition {
    conds.iter().find(|c| c.type_ == ty).expect(ty)
}

#[test]
fn reconciled_mode_policy_ready_unchanged() {
    let failing = health(Some(RunVerdict::Failed), 5);
    let clear = TriggerGate::Clear;
    // What the pre-#871 all-ready arm wrote.
    let before = io::set_ready(
        &[],
        Some(2),
        io::ReadyOutcome::Ready,
        "Reconciled",
        "SnapshotPolicy reconciled; retention enforced",
    );
    let conds = policy_ready_conditions(
        &before,
        Some(2),
        true,
        "",
        "",
        &run_readiness(ReadinessMode::Reconciled, &failing, &clear),
    );
    assert_eq!(
        find(&conds, crate::consts::READY_CONDITION),
        find(&before, crate::consts::READY_CONDITION),
        "Reconciled mode leaves Ready byte-identical"
    );
    let last = find(&conds, LAST_RUN_SUCCEEDED_CONDITION);
    assert_eq!(last.status, "False", "LastRunSucceeded is always written");
}

#[test]
fn run_outcome_mode_gates_only_the_all_ready_arm() {
    let failing = health(Some(RunVerdict::Failed), 1);
    let clear = TriggerGate::Clear;
    let run = run_readiness(ReadinessMode::RunOutcome, &failing, &clear);
    let conds = policy_ready_conditions(&[], Some(2), true, "", "", &run);
    let ready = find(&conds, crate::consts::READY_CONDITION);
    assert_eq!(ready.status, "False");
    assert_eq!(
        ready.reason,
        kopiur_api::consts::LAST_RUN_FAILED_READY_REASON
    );
    // A repository hold keeps precedence over the run outcome.
    let held = policy_ready_conditions(&[], Some(2), false, "RepositoryNotReady", "m", &run);
    assert_eq!(
        find(&held, crate::consts::READY_CONDITION).reason,
        crate::consts::REPOSITORY_NOT_READY_REASON
    );
    assert_eq!(find(&held, LAST_RUN_SUCCEEDED_CONDITION).status, "False");
    // Healed: both polarities.
    let fine = health(Some(RunVerdict::Succeeded), 0);
    let run = run_readiness(ReadinessMode::RunOutcome, &fine, &clear);
    let healed = policy_ready_conditions(&conds, Some(2), true, "", "", &run);
    assert_eq!(find(&healed, crate::consts::READY_CONDITION).status, "True");
    assert_eq!(find(&healed, LAST_RUN_SUCCEEDED_CONDITION).status, "True");
}

fn fold_of(cells: &[CellOutcome], folded_at: Option<DateTime<Utc>>) -> PolicyRunFold {
    PolicyRunFold {
        cells: cells.to_vec(),
        folded_at: folded_at.map(|t| t.to_rfc3339()),
        health: policy_run_health(cells),
    }
}

#[test]
fn final_status_writes_and_clears_run_outcome() {
    let r = rref("r");
    let cells = vec![cell("", RunVerdict::Failed, t(1), 1, "f1")];
    let p = single_policy();
    let body = final_status_body(
        &p,
        Some(2),
        Vec::new(),
        None,
        &[&r],
        &VerifyFold::Flat,
        &fold_of(&cells, None),
    )
    .expect("body");
    assert_eq!(
        body["runOutcome"]["cells"][0]["lastTerminalAt"],
        t(1).to_rfc3339()
    );
    // Every cell pruned: cleared once, then silent.
    let p = with_cells(single_policy(), &cells);
    let body = final_status_body(
        &p,
        Some(2),
        Vec::new(),
        None,
        &[&r],
        &VerifyFold::Flat,
        &fold_of(&[], None),
    )
    .expect("body");
    assert!(body["runOutcome"].is_null() && body.get("runOutcome").is_some());
    let body = final_status_body(
        &single_policy(),
        Some(2),
        Vec::new(),
        None,
        &[&r],
        &VerifyFold::Flat,
        &fold_of(&[], None),
    )
    .expect("body");
    assert!(body.get("runOutcome").is_none());
}

#[test]
fn live_cell_keys_mirror_the_verification_grid() {
    let r = rref("r");
    let single = crate::verification::VerifyMember {
        source_path: None,
        member_tag: None,
    };
    let p = single_policy();
    assert_eq!(
        live_cell_keys(&p, &[&r], Some(std::slice::from_ref(&single)), "ns"),
        Some(keys(&[""]))
    );
    let p = selector_policy();
    let tag = crate::verification::member_tag("/pvc/a");
    let m = member(&tag, "/pvc/a");
    assert_eq!(
        live_cell_keys(&p, &[&r], Some(std::slice::from_ref(&m)), "ns"),
        Some(keys(&[&pvc_key("a")]))
    );
    assert_eq!(
        live_cell_keys(&p, &[&r], Some(&[]), "ns"),
        None,
        "undecided"
    );
    assert_eq!(live_cell_keys(&p, &[&r], None, "ns"), None);
}
