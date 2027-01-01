use super::*;
use kopiur_api::testutil::from_yaml;
use kopiur_ui_model::views::RestorePhaseView;

mod older_operators;

#[test]
fn a_restore_row_shows_where_it_reads_and_writes_and_how_far_it_got() {
    let r: Restore = from_yaml(
        r#"
apiVersion: kopiur.home-operations.com/v1alpha1
kind: Restore
metadata: { name: recover-db, namespace: media }
spec:
  source: { snapshotRef: { name: nightly-1 } }
  target: { pvcRef: { name: data } }
status:
  phase: Restoring
  sourceKind: SnapshotRef
  timing: { startTime: "2026-09-08T12:00:00Z" }
  progress: { bytesRestored: 4096, filesRestored: 12 }
  resolved:
    kopiaSnapshotID: k123
    repository: { kind: Repository, name: nas, namespace: media }
"#,
    );
    let row = restore_row(&r, None);
    assert_eq!(row.namespace, "media");
    assert_eq!(row.name, "recover-db");
    assert_eq!(row.phase, Some(RestorePhaseView::Restoring));
    assert_eq!(row.source_kind.as_deref(), Some("SnapshotRef"));
    assert_eq!(row.target_kind, "PvcRef");
    assert_eq!(row.repository.as_deref(), Some("Repository/media/nas"));
    assert_eq!(row.kopia_snapshot_id.as_deref(), Some("k123"));
    assert_eq!(row.bytes_restored, Some(4096));
    assert_eq!(row.files_restored, Some(12));
    assert_eq!(row.end_time, None);
    assert!(row.claims.is_empty(), "a direct restore has no claims");
}

#[test]
fn an_unreconciled_restore_still_knows_its_own_source_and_target_kinds() {
    let fresh: Restore = from_yaml(
        r#"
apiVersion: kopiur.home-operations.com/v1alpha1
kind: Restore
metadata: { name: fresh, namespace: media }
spec:
  source: { fromPolicy: { name: nightly } }
  target: { pvc: { name: restored } }
"#,
    );
    let row = restore_row(&fresh, None);
    assert_eq!(row.phase, None);
    assert_eq!(
        row.source_kind.as_deref(),
        Some("FromPolicy"),
        "before status.sourceKind is pinned, the spec answers"
    );
    assert_eq!(row.target_kind, "Pvc");
}

#[test]
fn a_populator_restore_reports_one_row_per_claiming_pvc_in_a_stable_order() {
    let fanout: Restore = from_yaml(
        r#"
apiVersion: kopiur.home-operations.com/v1alpha1
kind: Restore
metadata: { name: populate, namespace: media }
spec:
  repository: { kind: ClusterRepository, name: shared }
  source: { identity: { username: kopiur, hostname: media, sourcePath: /data } }
  target: { populator: {} }
status:
  phase: Restoring
  claims:
    zeta:
      phase: Populating
      reason: PopulatingPrimePvc
    alpha:
      phase: Failed
      reason: MoverJobFailed
      message: "the mover exited 1"
    beta: {}
"#,
    );
    let row = restore_row(&fanout, None);
    assert_eq!(row.target_kind, "Populator");
    assert_eq!(
        row.repository.as_deref(),
        Some("ClusterRepository/shared"),
        "with no resolved pin yet, the explicit spec repository answers"
    );
    let pvcs: Vec<&str> = row.claims.iter().map(|c| c.pvc.as_str()).collect();
    assert_eq!(pvcs, vec!["alpha", "beta", "zeta"], "sorted by PVC name");
    assert_eq!(row.claims[0].phase, "Failed");
    assert_eq!(
        row.claims[0].message.as_deref(),
        Some("the mover exited 1"),
        "a message wins over the machine-readable reason"
    );
    assert_eq!(
        row.claims[1].phase, "Pending",
        "an unobserved claim is pending, not blank"
    );
    assert_eq!(row.claims[1].message, None);
    assert_eq!(row.claims[2].phase, "Populating");
    assert_eq!(
        row.claims[2].message.as_deref(),
        Some("PopulatingPrimePvc"),
        "with no message, the reason is the next best thing to show"
    );
}

/// The detail carries what the row cannot: the pinned resolution, the PVC
/// actually being written to, and the conditions. Each field is asserted
/// against the status path its doc names.
#[test]
fn the_detail_adds_the_resolved_source_target_and_conditions_the_row_omits() {
    let r: Restore = from_yaml(
        r#"
apiVersion: kopiur.home-operations.com/v1alpha1
kind: Restore
metadata: { name: recover-db, namespace: media }
spec:
  source: { snapshotRef: { name: nightly-1 } }
  target: { pvcRef: { name: data } }
status:
  phase: Restoring
  resolved:
    resolution: Snapshot
    kopiaSnapshotID: k123
    snapshotRef: { name: nightly-1 }
    pinnedAt: "2026-09-08T11:59:00Z"
    identity: { username: kopiur, hostname: media, sourcePath: /data }
    repository: { kind: Repository, name: nas, namespace: media }
  target:
    pvcRef: { name: data }
    pvcPrime: prime-u1
  conditions:
    - type: Ready
      status: "False"
      reason: Restoring
      message: "the mover is running"
      lastTransitionTime: "2026-09-08T12:00:00Z"
"#,
    );
    let detail = view_detail(&r, None, &Default::default());

    assert_eq!(detail.row.name, "recover-db", "the row rides along whole");

    let source = detail.source.expect("status.resolved is set");
    assert_eq!(source.resolution.as_deref(), Some("Snapshot"));
    let snapshot = source.snapshot.expect("a resolved snapshotRef");
    assert_eq!(snapshot.name, "nightly-1");
    assert_eq!(
        snapshot.namespace, "media",
        "an absent ref namespace resolves against the Restore's own, so the \
             SPA gets a link it can follow"
    );
    assert_eq!(source.pinned_at.as_deref(), Some("2026-09-08T11:59:00Z"));
    assert_eq!(source.identity.as_deref(), Some("kopiur@media:/data"));

    let target = detail.target.expect("status.target is set");
    assert_eq!(target.pvc.as_deref(), Some("data"));
    assert_eq!(target.pvc_prime.as_deref(), Some("prime-u1"));

    assert_eq!(detail.conditions.len(), 1);
    assert_eq!(detail.conditions[0].r#type, "Ready");
    assert_eq!(detail.conditions[0].reason.as_deref(), Some("Restoring"));

    assert!(detail.failure.is_none(), "the run has not failed");
    assert!(detail.log_tail.is_empty(), "no log was written");
}

/// A restore that resolved to NO snapshot is a *successful* restore of an
/// empty volume under `onMissingSnapshot: Continue`, not a failure — so the
/// detail must be able to say which of the two outcomes was pinned.
#[test]
fn a_restore_that_matched_no_snapshot_says_so_rather_than_looking_unresolved() {
    let r: Restore = from_yaml(
        r#"
apiVersion: kopiur.home-operations.com/v1alpha1
kind: Restore
metadata: { name: deploy-or-restore, namespace: media }
spec:
  source: { fromPolicy: { name: nightly } }
  target: { populator: {} }
status:
  phase: Completed
  resolved: { resolution: NoSnapshot }
"#,
    );
    let detail = view_detail(&r, None, &Default::default());
    let source = detail.source.expect("resolution was pinned");
    assert_eq!(source.resolution.as_deref(), Some("NoSnapshot"));
    assert!(source.snapshot.is_none(), "there was nothing to point at");
    assert!(source.identity.is_none());
}

/// #813: a direct restore waiting to run again after a repository outage
/// says how many attempts failed and when the next one is. The `attempts: 0`
/// record written at launch is bookkeeping, not something to show.
#[test]
fn a_restore_waiting_to_retry_reports_its_attempts_and_next_time() {
    let restore = |retry: &str| -> Restore {
        from_yaml(&format!(
            r#"
apiVersion: kopiur.home-operations.com/v1alpha1
kind: Restore
metadata: {{ name: back, namespace: media }}
spec:
  source: {{ snapshotRef: {{ name: nightly-1 }} }}
  target: {{ pvcRef: {{ name: data }} }}
status:
  phase: Pending
  retry: {retry}
"#
        ))
    };
    let waiting = view_detail(
        &restore(
            "{ attempts: 2, nextAttemptAt: \"2026-12-01T00:01:00Z\", \
             lastFailure: { class: RepositoryUnavailable, message: repository backend is unreachable } }",
        ),
        None,
        &Default::default(),
    );
    let retry = waiting.retry.expect("a counted failure is shown");
    assert_eq!(retry.attempts, 2);
    assert_eq!(
        retry.next_attempt_at.as_deref(),
        Some("2026-12-01T00:01:00Z")
    );
    assert_eq!(
        retry.last_failure.as_deref(),
        Some("repository backend is unreachable")
    );
    assert!(
        view_detail(&restore("{ attempts: 0 }"), None, &Default::default())
            .retry
            .is_none()
    );
    assert!(!retry.stopped, "it is waiting, so another attempt will run");
}

/// Greptile P2 on #815: a restore that gave up must not show a next attempt.
/// The controller stores the exhausted record without `nextAttemptAt`, and
/// the drawer used to render that as "due now".
#[test]
fn a_restore_that_stopped_retrying_never_reports_a_next_attempt() {
    let r: Restore = from_yaml(
        r#"
apiVersion: kopiur.home-operations.com/v1alpha1
kind: Restore
metadata: { name: back, namespace: media }
spec:
  source: { snapshotRef: { name: nightly-1 } }
  target: { pvcRef: { name: data } }
status:
  phase: Failed
  retry: { attempts: 1, nextAttemptAt: "2026-12-01T00:01:00Z" }
"#,
    );
    let retry = view_detail(&r, None, &Default::default())
        .retry
        .expect("the failed attempt is still shown");
    assert!(retry.stopped);
    assert_eq!(
        retry.next_attempt_at, None,
        "even a stale stamp is not shown"
    );
    assert_eq!(retry.attempts, 1);
}

/// Same rule as the snapshot detail: kopia's own text reaches the browser
/// only through `redact_text`.
#[test]
fn the_restore_log_tail_and_failure_message_are_redacted() {
    let leaky: Restore = from_yaml(
        r#"
apiVersion: kopiur.home-operations.com/v1alpha1
kind: Restore
metadata: { name: broken, namespace: media }
spec:
  source: { snapshotRef: { name: nightly-1 } }
  target: { pvcRef: { name: data } }
status:
  phase: Failed
  logTail: "connecting\nAWS_SECRET_ACCESS_KEY=wJalrXUtnFEMI rejected"
  failure:
    kopiaErrorClass: RepositoryUnreachable
    message: "auth failed: AWS_SECRET_ACCESS_KEY=wJalrXUtnFEMI"
    retryRecommended: false
    exitCode: 1
    op: "repository connect"
"#,
    );
    let detail = view_detail(&leaky, None, &Default::default());
    let joined = detail.log_tail.join("\n");
    assert!(
        !joined.contains("wJalrXUtnFEMI"),
        "a credential quoted back by kopia must not reach the browser: {joined}"
    );
    let failure = detail.failure.expect("the run failed");
    assert!(
        !failure
            .message
            .unwrap_or_default()
            .contains("wJalrXUtnFEMI"),
        "the failure message is redacted too"
    );
    assert_eq!(failure.op.as_deref(), Some("repository connect"));
    assert_eq!(failure.retry_recommended, Some(false));
}

/// A fresh restore has none of it, and that is `None`/empty rather than a
/// fabricated placeholder.
#[test]
fn an_unresolved_restore_has_no_source_target_or_conditions() {
    let fresh: Restore = from_yaml(
        r#"
apiVersion: kopiur.home-operations.com/v1alpha1
kind: Restore
metadata: { name: fresh, namespace: media }
spec:
  source: { snapshotRef: { name: nightly-1 } }
  target: { pvcRef: { name: data } }
"#,
    );
    let detail = view_detail(&fresh, None, &Default::default());
    assert!(detail.source.is_none());
    assert!(detail.target.is_none());
    assert!(detail.conditions.is_empty());
    assert!(detail.failure.is_none());
    assert!(detail.log_tail.is_empty());
}

#[test]
fn a_phase_this_build_does_not_know_is_carried_through_rather_than_blanked() {
    let odd: Restore = from_yaml(
        r#"
apiVersion: kopiur.home-operations.com/v1alpha1
kind: Restore
metadata: { name: odd, namespace: media }
spec:
  source: { snapshotRef: { name: nightly-1 } }
  target: { pvcRef: { name: data } }
status:
  phase: Verifying
  claims:
    alpha: { phase: Staging }
"#,
    );
    let row = restore_row(&odd, None);
    assert_eq!(
        row.phase,
        Some(RestorePhaseView::Unknown {
            raw: "Verifying".into()
        })
    );
    assert_eq!(row.claims[0].phase, "Staging");
}
