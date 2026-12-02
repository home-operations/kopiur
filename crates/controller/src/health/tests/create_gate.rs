use super::*;

// ---- Part A: the create decision ---------------------------------------

/// The Part A truth table, end to end: spec flag + pin + ack + PHASE ⇒ may
/// this launch create?
///
/// It reads through `create_gate` → `effective_create` because that is the
/// only path production has. The `auto_create_allowed` bool adapter this test
/// used to call was deleted after review round 1: it answered "may create?"
/// without the phase, which is precisely the question that has no safe answer
/// — its own doctest asserted `(true, Some(id), Some(id)) == true`, the
/// "Ready + standing ack ⇒ create" verdict C1 forbids. Keeping a `pub` helper
/// that can be asked the phase-blind question is how the next call site gets
/// it wrong.
#[test]
fn auto_create_only_on_first_bootstrap() {
    let may_create = |spec: bool, pin: Option<&str>, ack: Option<&str>, reinit: bool| {
        effective_create(create_gate(spec, pin, ack), reinit).allowed
    };
    let id = Some("kopia-unique-id");

    // Opted in, never bootstrapped → may create (first bootstrap). No phase
    // can change that: a repository with no pin has nothing to protect.
    assert!(may_create(true, None, None, false));
    assert!(may_create(true, None, None, true));

    // Once-Ready (pinned uniqueId) → NEVER create, even though
    // create.enabled. The load-bearing data-safety invariant.
    assert!(!may_create(true, id, None, false));
    assert!(!may_create(true, id, None, true));

    // Not opted in → never create regardless.
    assert!(!may_create(false, None, None, false));
    assert!(!may_create(false, id, None, false));
    assert!(!may_create(false, id, id, false));

    // The ONE way through the pin: the human acked THIS id (#435) AND the
    // repository has left `Ready`. The ack alone is not enough — see
    // `an_ack_grants_create_only_once_the_repository_has_left_ready`.
    assert!(!may_create(true, id, id, false));
    assert!(may_create(true, id, id, true));
}

#[test]
fn create_gate_truth_table() {
    use CreateGate::*;
    // spec off: always DisabledBySpec, but it REPORTS the pin so one message
    // can name both fixes (#435 — otherwise the user enables create, then
    // discovers the pin and has to diagnose twice).
    assert_eq!(
        create_gate(false, None, None),
        DisabledBySpec { also_pinned: false }
    );
    assert_eq!(
        create_gate(false, Some("U1"), None),
        DisabledBySpec { also_pinned: true }
    );
    // A valid-looking ack does NOT unblock a spec that never opted in.
    assert_eq!(
        create_gate(false, Some("U1"), Some("U1")),
        DisabledBySpec { also_pinned: true }
    );

    // spec on, never bootstrapped: the first-bootstrap create.
    assert_eq!(
        create_gate(true, None, None),
        Allowed {
            via_reinit_ack: false
        }
    );
    // An ack with NO pin is inert: there is nothing to re-initialize, and it
    // must not masquerade as a re-init pass (which forces a fresh seed).
    assert_eq!(
        create_gate(true, None, Some("U1")),
        Allowed {
            via_reinit_ack: false
        }
    );
    assert_eq!(
        create_gate(true, Some(""), Some("U1")),
        Allowed {
            via_reinit_ack: false
        }
    );

    // spec on, pinned: the data-safety block, and the one way through it.
    assert_eq!(create_gate(true, Some("U1"), None), PinnedOnceReady);
    assert_eq!(create_gate(true, Some("U1"), Some("")), PinnedOnceReady);
    assert_eq!(create_gate(true, Some("U1"), Some("U2")), PinnedOnceReady);
    assert_eq!(
        create_gate(true, Some("U1"), Some("U1")),
        Allowed {
            via_reinit_ack: true
        }
    );

    // Self-terminating: once the ack'd re-init mints U2, the SAME annotation
    // value (U1, still sitting in the GitOps manifest) is inert — a second
    // wipe parks again and needs a fresh ack naming U2.
    assert_eq!(create_gate(true, Some("U2"), Some("U1")), PinnedOnceReady);
}

/// Review C1, the data-safety regression guard: an ack is a create
/// permission ONLY while the repository has left `Ready`.
///
/// The bug it pins: `create_enabled` was read straight off `CreateGate`, so a
/// `Ready` repository carrying a standing valid ack shipped
/// `auto_create: true` on its ordinary health probe. `probe_only` gates only
/// the mover's catalog listing — `bootstrap_init_action` still returns
/// `Create` for `NotFound` + `auto_create` — so a wipe under that ack was
/// silently re-created into an empty repository, with no phase transition and
/// no vanish alert. Worse, a probe never rebinds identity, so
/// `status.uniqueId` kept naming the destroyed repository and the ack stayed
/// valid: the repository was armed to do it again on every future wipe.
#[test]
fn an_ack_grants_create_only_once_the_repository_has_left_ready() {
    use kopiur_mover::workspec::CreateBlock;

    let acked = CreateGate::Allowed {
        via_reinit_ack: true,
    };
    // Ready (reinit_requested = false): DORMANT. No create, and the block
    // reason is the same one an unacked pinned repository gets, so a wipe
    // observed in this window still reports the re-initialize hint.
    let ready = effective_create(acked, false);
    assert!(
        !ready.allowed,
        "a standing ack on a Ready repository must NEVER arm create"
    );
    assert_eq!(
        ready.block,
        Some(CreateBlock::OnceReadyPinned {
            also_spec_disabled: false
        })
    );
    // Not Ready (Failed/Degraded): armed — this is the whole feature.
    let armed = effective_create(acked, true);
    assert!(armed.allowed);
    assert_eq!(armed.block, None);

    // An ordinary first bootstrap is unaffected by the phase gate.
    let first = CreateGate::Allowed {
        via_reinit_ack: false,
    };
    for reinit in [false, true] {
        let e = effective_create(first, reinit);
        assert!(e.allowed, "first bootstrap, reinit_requested={reinit}");
        assert_eq!(e.block, None);
    }

    // Every blocking gate keeps its reason whatever the phase says — a
    // `reinit_requested` can only ever be true for the acked gate anyway, but
    // the mapping must not depend on that to stay correct.
    for reinit in [false, true] {
        assert_eq!(
            effective_create(CreateGate::PinnedOnceReady, reinit),
            EffectiveCreate {
                allowed: false,
                block: Some(CreateBlock::OnceReadyPinned {
                    also_spec_disabled: false
                }),
                via_reinit_ack: false,
            }
        );
        assert_eq!(
            effective_create(CreateGate::DisabledBySpec { also_pinned: false }, reinit),
            EffectiveCreate {
                allowed: false,
                block: Some(CreateBlock::SpecDisabled),
                via_reinit_ack: false,
            }
        );
        assert_eq!(
            effective_create(CreateGate::DisabledBySpec { also_pinned: true }, reinit),
            EffectiveCreate {
                allowed: false,
                block: Some(CreateBlock::OnceReadyPinned {
                    also_spec_disabled: true
                }),
                via_reinit_ack: false,
            }
        );
    }

    // `allowed` and `block` are two halves of one answer and must never
    // disagree: a block reason with create allowed would be a message about
    // a decline that did not happen.
    for gate in [
        CreateGate::Allowed {
            via_reinit_ack: false,
        },
        CreateGate::Allowed {
            via_reinit_ack: true,
        },
        CreateGate::DisabledBySpec { also_pinned: false },
        CreateGate::DisabledBySpec { also_pinned: true },
        CreateGate::PinnedOnceReady,
    ] {
        for reinit in [false, true] {
            let e = effective_create(gate, reinit);
            assert_eq!(
                e.allowed,
                e.block.is_none(),
                "{gate:?} / reinit={reinit}: allowed and block disagree"
            );
        }
    }
}

/// The Alert-mode contract survives a standing ack. Under
/// `onFailure: Alert` a wiped repository stays `Ready` forever, so
/// `reinit_requested` is never true and create is never armed — which is what
/// `health_probe/alert_mode.rs::alert_mode_probe_alerts_on_wipe_but_stays_ready_and_
/// never_recreates` asserts end to end.
#[test]
fn alert_mode_never_arms_create_however_valid_the_ack() {
    let gate = create_gate(true, Some("U1"), Some("U1"));
    assert_eq!(
        gate,
        CreateGate::Allowed {
            via_reinit_ack: true
        }
    );
    // Alert keeps the phase `Ready` through every failure ⇒ reinit_requested
    // is always false ⇒ create stays shut.
    assert!(!effective_create(gate, false).allowed);
}

/// Review wave 2, finding 1a: the ack is armed ONLY by the wiped-repository
/// verdict — `Ready`/`Bootstrapped` = `RepositoryReinitializeBlocked` or the
/// breaker's `BackendReachable` = `RepositoryVanished`. Every other parked
/// reason (an unreachable backend, a wrong password, a deadline, an unbound
/// mount reported as a plain `NotFound`) leaves a standing GitOps ack
/// dormant, naming the reason that keeps it so.
#[test]
fn a_standing_ack_is_armed_only_by_the_wiped_repository_verdict() {
    let cond = |type_: &str, reason: &str| Condition {
        type_: type_.to_string(),
        status: "False".to_string(),
        reason: reason.to_string(),
        message: "x".to_string(),
        last_transition_time: k8s_openapi::apimachinery::pkg::apis::meta::v1::Time(
            k8s_openapi::jiff::Timestamp::now(),
        ),
        observed_generation: None,
    };
    let ready = crate::consts::READY_CONDITION;
    let blocked = crate::consts::REPOSITORY_REINITIALIZE_BLOCKED_REASON;

    // Armed: the terminal park, on either condition that carries it.
    assert_eq!(
        reinit_ack_arming(&[cond(ready, blocked)]),
        ReinitAckArming::Armed
    );
    assert_eq!(
        reinit_ack_arming(&[cond(REPOSITORY_BOOTSTRAPPED_CONDITION, blocked)]),
        ReinitAckArming::Armed
    );
    // Armed: the breaker's vanish verdict (Degraded, before the park).
    assert_eq!(
        reinit_ack_arming(&[
            cond(ready, BACKEND_UNREACHABLE_REASON),
            cond(BACKEND_REACHABLE_CONDITION, REPOSITORY_VANISHED_REASON),
        ]),
        ReinitAckArming::Armed
    );
    // Dormant: every other verdict names itself.
    for other in [
        BACKEND_UNREACHABLE_REASON,
        BOOTSTRAP_DEADLINE_EXCEEDED_REASON,
        "AuthFailure",
        "RepositoryUnavailable",
    ] {
        assert_eq!(
            reinit_ack_arming(&[
                cond(ready, other),
                cond(BACKEND_REACHABLE_CONDITION, BACKEND_UNREACHABLE_REASON),
            ]),
            ReinitAckArming::Dormant {
                reason: other.to_string()
            },
            "{other}"
        );
    }
    // Dormant: no verdict at all (a brand-new or hand-cleared status).
    assert_eq!(
        reinit_ack_arming(&[]),
        ReinitAckArming::Dormant {
            reason: "none".into()
        }
    );

    // The single `reinit_requested` predicate: phase × ack × verdict.
    let armed = ReinitAckArming::Armed;
    let dormant = ReinitAckArming::Dormant {
        reason: BACKEND_UNREACHABLE_REASON.into(),
    };
    for (ready, valid, arming, expect) in [
        (false, true, &armed, true),
        (false, true, &dormant, false), // finding 1a: the second lock
        (true, true, &armed, false),    // review C1: the phase lock
        (true, true, &dormant, false),
        (false, false, &armed, false), // no/mismatched ack
        (false, false, &dormant, false),
        (true, false, &armed, false),
        (true, false, &dormant, false),
    ] {
        assert_eq!(
            reinit_requested(ready, valid, arming),
            expect,
            "ready={ready} valid={valid} arming={arming:?}"
        );
    }

    // The Warning fires for exactly the dormant-with-valid-ack cell, and
    // names the verdict.
    assert_eq!(
        report_reinit_ack_dormant(false, Some("U1"), Some("U1"), &dormant),
        Some(BACKEND_UNREACHABLE_REASON.to_string())
    );
    assert_eq!(
        report_reinit_ack_dormant(false, Some("U1"), Some("U1"), &armed),
        None
    );
    assert_eq!(
        report_reinit_ack_dormant(true, Some("U1"), Some("U1"), &dormant),
        None,
        "Ready: the ack is inert and silent, whatever the verdict"
    );
    assert_eq!(
        report_reinit_ack_dormant(false, Some("U1"), Some("U2"), &dormant),
        None,
        "a MISMATCHED ack is the InvalidReinitializeAck Warning, not this one"
    );
    assert_eq!(
        report_reinit_ack_dormant(false, None, Some("U1"), &dormant),
        None
    );
}

/// Finding 1b's controller half: `via_reinit_ack` rides with `allowed` only
/// on the acked-and-armed arm, and the typed grant the mover-side gate
/// consumes is derived from the pair — never from the raw gate.
#[test]
fn effective_create_marks_an_acked_create_and_grants_it_typed() {
    use kopiur_mover::bootstrap::CreateGrant;
    let acked = CreateGate::Allowed {
        via_reinit_ack: true,
    };
    let armed = effective_create(acked, true);
    assert!(armed.allowed && armed.via_reinit_ack);
    assert_eq!(armed.grant(), CreateGrant::ReinitAck);

    let first = effective_create(
        CreateGate::Allowed {
            via_reinit_ack: false,
        },
        false,
    );
    assert!(first.allowed && !first.via_reinit_ack);
    assert_eq!(first.grant(), CreateGrant::Enabled);

    for shut in [
        effective_create(acked, false),
        effective_create(CreateGate::PinnedOnceReady, true),
        effective_create(CreateGate::DisabledBySpec { also_pinned: false }, true),
        effective_create(CreateGate::DisabledBySpec { also_pinned: true }, false),
    ] {
        assert!(!shut.allowed && !shut.via_reinit_ack, "{shut:?}");
        assert_eq!(shut.grant(), CreateGrant::Denied);
    }
}

#[test]
fn reinit_ack_mismatch_is_only_for_a_present_non_matching_ack() {
    assert!(reinit_ack_mismatched(Some("U1"), Some("U2")));
    assert!(!reinit_ack_mismatched(Some("U1"), Some("U1")));
    assert!(!reinit_ack_mismatched(Some("U1"), None));
    assert!(!reinit_ack_mismatched(None, Some("U1")));
    assert!(!reinit_ack_mismatched(Some("U1"), Some("")));
}

/// Review I2: the mismatch Warning is `Ready`-gated, so a successful
/// re-initialize does not leave a permanent Warning on the healthy
/// repository it just fixed.
#[test]
fn a_stale_ack_is_reported_only_while_the_repository_is_not_ready() {
    // The exact post-re-initialize state: pin rotated to U2, the user's
    // annotation still says U1, repository healthy. Silent.
    assert!(!report_reinit_ack_mismatch(true, Some("U2"), Some("U1")));
    // The same annotation on a repository that has since gone Failed IS
    // worth reporting: an ack could act here, and this one cannot.
    assert!(report_reinit_ack_mismatch(false, Some("U2"), Some("U1")));
    // A typo'd ack while the repository is parked — the case the Warning
    // exists for — still fires.
    assert!(report_reinit_ack_mismatch(false, Some("U1"), Some("typo")));
    // A matching ack is never a mismatch, in either phase.
    assert!(!report_reinit_ack_mismatch(false, Some("U1"), Some("U1")));
    assert!(!report_reinit_ack_mismatch(true, Some("U1"), Some("U1")));
    // No ack, or no pin: nothing to say.
    assert!(!report_reinit_ack_mismatch(false, Some("U1"), None));
    assert!(!report_reinit_ack_mismatch(false, None, Some("U1")));
}

#[test]
fn reinit_success_heals_the_breaker_through_the_existing_fold() {
    // 1.1b: an ack'd re-init is a strict (non-probe) bootstrap, and its
    // success must reset the #345 breaker. There is deliberately NO second
    // reset path — `success_fold(probe_run = false, ..)` already returns
    // `Heal`, which nulls the failure counters, stamps `lastHealthyAt` and
    // re-asserts `BackendReachable=True`.
    let degraded = RepositoryHealthStatus {
        last_probe_at: Some("2026-01-01T00:05:00Z".into()),
        consecutive_probe_failures: Some(7),
        first_failure_at: Some("2026-01-01T00:00:00Z".into()),
        probe_attempt_at: Some("2026-01-01T00:05:00Z".into()),
        ..Default::default()
    };
    let fold = success_fold(false, Some(&degraded), false, "2026-01-01T01:00:00Z")
        .expect("a strict success on a degraded repository must heal");
    assert_eq!(fold.reason, SuccessFoldReason::Heal);
}
