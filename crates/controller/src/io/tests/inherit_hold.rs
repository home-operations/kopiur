use super::*;

// --- #464: the dedicated hold for an unresolvable live-pod inherit -----------
//
// Before #464 a `workloadSelector` matching no pod (the workload scaled to zero — precisely
// when a quiesced backup is most useful) surfaced as a generic transient `MissingDependency`
// with no condition: nothing named the selector, and the run re-checked every 30s forever.
// These pin the replacement: a typed hold whose message names the selector, behind its own
// REGISTERED gate so `kubectl kopiur doctor` can see the park.

#[test]
fn inherit_source_missing_message_is_exactly_this_text() {
    // Pinned verbatim, not by substring: this string IS the user-facing artifact (the
    // condition message and the Warning Event note), and the reporter's ask in #464 was
    // specifically that it NAME the selector that matched nothing.
    //
    // It is also pinned SHORT. The first cut restated all three remediation levers that the
    // resolver cause already carries, twice over at ~1050 characters — poor signal for a
    // `kubectl describe` at 3am. The cause owns the levers; the wrapper owns the framing and
    // the park contract.
    let msg = inherit_source_missing_message(
        "workloadSelector `app=postgres,tier=db`",
        "no pod matches mover.inheritSecurityContextFrom (`app=postgres,tier=db`) in namespace \
         `billing`.",
    );
    assert_eq!(
        msg,
        "mover.inheritSecurityContextFrom (workloadSelector `app=postgres,tier=db`) found \
         nothing to inherit and no fallback UID is set, so the run is held rather than run as \
         the wrong UID. no pod matches mover.inheritSecurityContextFrom (`app=postgres,tier=db`) \
         in namespace `billing`. The run stays `Pending`, re-checks every few minutes, and \
         starts once this is fixed."
    );
    // Byte-stable across renders: the message rides a 300s requeue, so a volatile byte would
    // re-write status every pass, wake the primary watch and hot-loop the reconciler.
    assert_eq!(
        msg,
        inherit_source_missing_message(
            "workloadSelector `app=postgres,tier=db`",
            "no pod matches mover.inheritSecurityContextFrom (`app=postgres,tier=db`) in \
             namespace `billing`."
        )
    );
    // …and no lever is stated twice. The cause here names all three; the wrapper adds none.
    assert_eq!(
        msg.matches("mover.securityContext.runAsUser").count(),
        0,
        "the wrapper must not restate a lever the cause owns: {msg}"
    );
}

#[test]
fn the_hold_message_never_runs_a_cause_into_the_next_sentence() {
    // Two resolver causes do NOT end in punctuation — the empty-selector one ends
    // `(UID/GID match)` and the missing-container one ends in a backticked field name — and
    // both used to run straight on into the wrapper's next sentence.
    let pod = pod_with(Some("Running"), &[("app", Some(1000))], None);
    let unpunctuated = [
        inherited_security_context_from_pods(&[pod], Some("nope"), "billing", "app=x")
            .unwrap_err()
            .to_string(),
        "mover.inheritSecurityContextFrom.podSelector is empty in namespace `billing`. Fix: \
         set matchLabels or matchExpressions to select the workload pod to inherit from"
            .to_string(),
    ];
    for cause in &unpunctuated {
        assert!(
            !cause.trim_end().ends_with('.'),
            "fixture must be unpunctuated or this test proves nothing: {cause}"
        );
        let msg = inherit_source_missing_message("workloadSelector `app=x`", cause);
        assert!(
            msg.contains(". The run stays `Pending`"),
            "the cause must be terminated before the park contract: {msg}"
        );
    }
    // An already-punctuated cause is not double-punctuated.
    let msg = inherit_source_missing_message("workloadSelector `app=x`", "no pod matches.");
    assert!(!msg.contains(".."), "{msg}");

    // The empty-`podSelector` case must LEAD with the selector fix, not with "scale the
    // workload up" — the workload is fine there, only the selector is empty. That ordering is
    // now the resolver cause's, which is why the wrapper adds no levers of its own.
    let empty = &unpunctuated[1];
    let msg = inherit_source_missing_message("workloadSelector with an empty podSelector", empty);
    let fix_at = msg.find("set matchLabels").expect("selector fix is named");
    assert!(
        !msg[..fix_at].contains("workload back up") && !msg[..fix_at].contains("Scale it up"),
        "nothing may suggest scaling before the selector fix here: {msg}"
    );
}

#[test]
fn the_hold_message_carries_the_resolver_cause_for_every_unresolvable_shape() {
    // The three cases that reach the hold — no pod matched, the named container is absent, the
    // pod sets no context at all — each contribute their OWN resolver sentence, so the held
    // object explains which of the three it is rather than a single generic phrasing. And
    // since the wrapper no longer restates any lever, the cause is now the ONLY place the fix
    // comes from: each case must carry one.
    let pod = pod_with(Some("Running"), &[("app", Some(1000))], None);
    let bare = pod_with(Some("Running"), &[("app", None)], None);
    // The inner String, exactly as `resolve_mover_security_contexts` destructures it — not
    // `Error::to_string()`, which prefixes "missing dependency: " that never reaches the user.
    let reason = |e: crate::error::Error| match e {
        crate::error::Error::MissingDependency(m) => m,
        other => panic!("expected MissingDependency, got {other}"),
    };
    let cases = [
        (
            reason(
                inherited_security_context_from_pods(&[], Some("app"), "billing", "app=x")
                    .unwrap_err(),
            ),
            "no pod matches",
            "mover.securityContext.runAsUser",
        ),
        (
            reason(
                inherited_security_context_from_pods(&[pod], Some("nope"), "billing", "app=x")
                    .unwrap_err(),
            ),
            "no container `nope`",
            "inheritSecurityContextFrom.container",
        ),
        (
            reason(
                inherited_security_context_from_pods(&[bare], Some("app"), "billing", "app=x")
                    .unwrap_err(),
            ),
            "sets no securityContext",
            "mover.securityContext.runAsUser",
        ),
    ];
    for (cause, diagnosis, fix) in &cases {
        let msg = inherit_source_missing_message("workloadSelector `app=x`", cause);
        assert!(msg.contains("app=x"), "the selector must be named: {msg}");
        assert!(msg.contains("held"), "the run is held, say so: {msg}");
        assert!(
            msg.contains("re-checks every few minutes"),
            "the park/re-check contract is the wrapper's job: {msg}"
        );
        assert!(
            msg.contains(diagnosis),
            "the cause's own diagnosis must survive verbatim: {msg}"
        );
        assert!(
            msg.contains(fix),
            "with the wrapper silent on levers, the cause must carry the fix: {msg}"
        );
        // Bounded: the whole point of the trim. The first cut was ~1050 characters with every
        // lever said twice; the ceiling here is the wrapper's ~310 characters of framing plus
        // the longest single resolver cause, with no duplication left to remove. A regression
        // that re-adds a restated lever pushes past this.
        assert!(msg.len() <= 800, "{} chars is too long: {msg}", msg.len());
    }
}

#[test]
fn only_live_pod_inherit_modes_earn_the_dedicated_hold() {
    use k8s_openapi::apimachinery::pkg::apis::meta::v1::LabelSelector;
    use kopiur_api::common::{
        InheritSecurityContextFrom, PodSelector, PvcConsumerInherit, SnapshotInherit,
    };

    // `workloadSelector`: the rendered query is what the message names.
    let sel = InheritSecurityContextFrom::WorkloadSelector(PodSelector {
        pod_selector: LabelSelector {
            match_labels: Some(std::collections::BTreeMap::from([(
                "app".to_string(),
                "pg".to_string(),
            )])),
            match_expressions: None,
        },
        container: None,
    });
    assert_eq!(
        live_inherit_source_label(Some(&sel), None).as_deref(),
        Some("workloadSelector `app=pg`")
    );

    // An empty selector is still the selector's fault, and still a hold — but it must not
    // render as an empty pair of backticks, which reads like a rendering bug.
    let empty = InheritSecurityContextFrom::WorkloadSelector(PodSelector {
        pod_selector: LabelSelector::default(),
        container: None,
    });
    assert_eq!(
        live_inherit_source_label(Some(&empty), None).as_deref(),
        Some("workloadSelector with an empty podSelector")
    );

    // `pvcConsumer` names the claim whose consumer was hunted.
    let pvc = InheritSecurityContextFrom::PvcConsumer(PvcConsumerInherit::default());
    assert_eq!(
        live_inherit_source_label(Some(&pvc), Some("pg-data")).as_deref(),
        Some("pvcConsumer of source PVC `pg-data`")
    );

    // …but `pvcConsumer` on a run with NO source PVC is a spec error, not an absent workload.
    // "Bring the workload back up" would be the wrong advice, so it keeps its existing
    // transient propagation instead of earning the hold.
    assert_eq!(live_inherit_source_label(Some(&pvc), None), None);

    // The restore-only `snapshot` variant is NOT this hold: its unresolvable case is the
    // `MissingRecordedIdentity` hold the restore reconciler already writes, and stealing it
    // here would replace that condition with a message telling the user to scale up a workload
    // that has nothing to do with it.
    let snap = InheritSecurityContextFrom::Snapshot(SnapshotInherit::default());
    assert_eq!(
        live_inherit_source_label(Some(&snap), Some("pg-data")),
        None
    );

    // No inherit requested at all: nothing to hold on.
    assert_eq!(live_inherit_source_label(None, Some("pg-data")), None);
}

#[test]
fn conditions_from_status_preserves_the_healthy_conditions_beside_a_malformed_one() {
    // The generic park re-reads the live object through JSON (no trait in this repo exposes
    // `status.conditions` across kinds). A `conditions` patch REPLACES the array, so dropping
    // the whole extraction on one unparseable entry would ERASE every healthy condition next
    // to it — the same clobber the live re-read exists to prevent.
    let status = serde_json::json!({
        "conditions": [
            {
                "type": "Ready",
                "status": "False",
                "reason": "Pending",
                "message": "waiting",
                "lastTransitionTime": "2026-01-01T00:00:00Z",
            },
            { "type": "Garbage" },
            {
                "type": "SecurityContextCompatible",
                "status": "Unknown",
                "reason": "Undecidable",
                "message": "cannot tell",
                "lastTransitionTime": "2026-01-01T00:00:00Z",
            },
        ],
    });
    let conds = conditions_from_status(Some(&status));
    let types: Vec<&str> = conds.iter().map(|c| c.type_.as_str()).collect();
    assert_eq!(types, vec!["Ready", "SecurityContextCompatible"]);

    // A status with no conditions, and no status at all, are both simply empty.
    assert!(conditions_from_status(Some(&serde_json::json!({ "phase": "Pending" }))).is_empty());
    assert!(conditions_from_status(None).is_empty());

    // …and the upsert then ADDS the gate rather than replacing a healthy condition.
    let after = upsert_gate(
        &conds,
        &kopiur_api::gates::INHERIT_SOURCE_MISSING_GATE,
        "held",
        Some(3),
    );
    assert_eq!(after.len(), 3);
    assert_eq!(
        after[2].type_,
        kopiur_api::consts::SECURITY_CONTEXT_RESOLVED_CONDITION
    );
    assert_eq!(
        after[2].reason,
        kopiur_api::consts::INHERIT_SOURCE_MISSING_REASON
    );
    assert_eq!(after[2].status, "False");
}

#[test]
fn inherit_source_heal_conditions_clears_a_standing_hold_in_place() {
    // Important-1. The object that was PARKED is the object that then runs, and `doctor`
    // suppresses a stale gate only for a TERMINAL phase — so a `Running` Snapshot still
    // carrying `SecurityContextResolved=False` is reported as "blocked … it will wait forever",
    // which is the inverse of the false diagnosis this condition exists to prevent, in the
    // same tool. The heal is what makes that impossible.
    let ready = upsert_condition(&[], "Ready", false, "Pending", "waiting", Some(3));
    let held = upsert_gate(
        &ready,
        &kopiur_api::gates::INHERIT_SOURCE_MISSING_GATE,
        "held: the workload is scaled to zero",
        Some(3),
    );
    let healed = inherit_source_heal_conditions(&held, Some(3)).expect("a standing hold heals");
    // ORDER-STABLE upsert: the gate is replaced IN PLACE, and the unrelated condition beside
    // it survives untouched. An append-at-the-end heal would reorder the array on every
    // alternating write and hot-loop the primary watch.
    assert_eq!(healed.len(), 2);
    assert_eq!(healed[0].type_, "Ready");
    assert_eq!(
        healed[1].type_,
        kopiur_api::consts::SECURITY_CONTEXT_RESOLVED_CONDITION
    );
    assert_eq!(healed[1].status, "True");
    assert_eq!(
        healed[1].reason,
        kopiur_api::consts::INHERIT_SOURCE_RESOLVED_REASON
    );

    // The healed `True` must be invisible to the gate registry — neither a match nor a
    // reason-agnostic trip — or `doctor` would read it as an unregistered gate from a newer
    // operator and hand the user an upgrade-your-plugin diagnosis for a healthy run.
    for g in kopiur_api::gates::STRUCTURAL_GATES {
        assert!(
            !g.matches(&healed[1].type_, &healed[1].status, &healed[1].reason),
            "{g:?} must not match the healed True"
        );
        assert!(
            !g.trips(&healed[1].type_, &healed[1].status),
            "{g:?} must not trip on the healed True"
        );
    }
}

#[test]
fn inherit_source_heal_conditions_writes_nothing_when_no_hold_is_standing() {
    // The guard that keeps the heal off the hot-loop: a run that was never held (the
    // overwhelming majority) must produce NO patch at all, so its status stays byte-identical
    // to a build without the gate. Same contract as `snapshot::slot_heal_conditions`.
    assert!(inherit_source_heal_conditions(&[], Some(1)).is_none());

    let unrelated = upsert_gate(
        &[],
        &kopiur_api::gates::PRIVILEGED_MOVER_GATE,
        "not this gate",
        Some(1),
    );
    assert!(inherit_source_heal_conditions(&unrelated, Some(1)).is_none());

    // Already healed: idempotent, so the second reconcile writes nothing.
    let healed = inherit_source_heal_conditions(
        &upsert_gate(
            &[],
            &kopiur_api::gates::INHERIT_SOURCE_MISSING_GATE,
            "held",
            Some(1),
        ),
        Some(1),
    )
    .expect("first heal writes");
    assert!(
        inherit_source_heal_conditions(&healed, Some(1)).is_none(),
        "the heal must be idempotent or it re-patches every reconcile"
    );
}

#[test]
fn inherit_source_heal_also_clears_an_unknown_status_hold() {
    // The guard is `status != "True"`, not `status == "False"`: a tri-state or newer-operator
    // `Unknown` on this condition is still a non-healthy standing value that must be cleared
    // once resolution succeeds, exactly like the `MoverPermitted` heal it copies.
    let unknown = upsert_condition_status(
        &[],
        kopiur_api::consts::SECURITY_CONTEXT_RESOLVED_CONDITION,
        "Unknown",
        "SomeFutureReason",
        "cannot tell",
        Some(2),
    );
    let healed = inherit_source_heal_conditions(&unknown, Some(2)).expect("Unknown heals too");
    assert_eq!(healed[0].status, "True");
}

#[test]
fn the_inherit_hold_is_structural_and_keeps_its_own_event_reason() {
    // The hold must requeue on the slow structural cadence (300s), not the fast transient one
    // the old `MissingDependency` used, and its Event must carry the SAME reason as the
    // registered gate so the condition and the Event read as one signal.
    let err = crate::error::Error::InheritSourceMissing(inherit_source_missing_message(
        "workloadSelector `app=pg`",
        "no pod matches.",
    ));
    assert_eq!(err.class(), crate::error::ErrorClass::Structural);
    let event = reconcile_failure_event(&err, 65532);
    assert_eq!(
        event.reason,
        kopiur_api::consts::INHERIT_SOURCE_MISSING_REASON
    );
    assert_eq!(
        event.action,
        crate::consts::SCALE_WORKLOAD_OR_PIN_MOVER_UID_ACTION
    );
    assert!(event.note.contains("app=pg"), "{}", event.note);
}
