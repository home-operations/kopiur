//! #829: whether a terminal run owes its `afterSnapshot` hooks is decided from
//! the launch-time pin, never from the live policy's shape.

use super::*;
use crate::snapshot_policy::{Hook, Hooks, HttpRequestHook};

fn notify() -> Hook {
    Hook::HttpRequest(HttpRequestHook {
        url: "https://example.invalid/notify".into(),
        method: None,
        body: None,
        headers: Vec::new(),
        timeout: None,
        continue_on_failure: false,
    })
}

fn hooks(before: usize, after: usize) -> Hooks {
    Hooks {
        before_snapshot: (0..before).map(|_| notify()).collect(),
        after_snapshot: (0..after).map(|_| notify()).collect(),
    }
}

fn status(plan: Option<PostHookPlan>, pre: bool, post: bool) -> HookExecutionStatus {
    let at = || Some("2026-12-04T09:00:00Z".to_string());
    HookExecutionStatus {
        post_plan: plan,
        pre_completed_at: if pre { at() } else { None },
        post_completed_at: if post { at() } else { None },
    }
}

#[test]
fn the_plan_arms_only_on_after_snapshot_hooks() {
    assert_eq!(PostHookPlan::for_hooks(None), PostHookPlan::NotArmed);
    assert_eq!(
        PostHookPlan::for_hooks(Some(&hooks(0, 0))),
        PostHookPlan::NotArmed
    );
    // beforeSnapshot alone owes nothing at the end of the run.
    assert_eq!(
        PostHookPlan::for_hooks(Some(&hooks(2, 0))),
        PostHookPlan::NotArmed
    );
    assert_eq!(
        PostHookPlan::for_hooks(Some(&hooks(0, 1))),
        PostHookPlan::Armed
    );
    assert_eq!(
        PostHookPlan::for_hooks(Some(&hooks(1, 1))),
        PostHookPlan::Armed
    );
}

#[test]
fn issue_829_a_run_that_ended_before_the_policy_had_hooks_owes_none() {
    // Exactly the reported shape: a Snapshot that reached `Failed` with no hook
    // bookkeeping at all. Before the fix this ran the newly added afterSnapshot
    // hooks on its next steady-state reconcile.
    assert_eq!(post_hook_decision(None), PostHookDecision::NotOwed);
    assert_eq!(
        post_hook_decision(Some(&HookExecutionStatus::default())),
        PostHookDecision::NotOwed
    );
}

#[test]
fn a_pinned_plan_decides_regardless_of_pre_hooks() {
    assert_eq!(
        post_hook_decision(Some(&status(Some(PostHookPlan::Armed), false, false))),
        PostHookDecision::Run,
        "an afterSnapshot-only policy arms without any beforeSnapshot stamp"
    );
    assert_eq!(
        post_hook_decision(Some(&status(Some(PostHookPlan::Armed), true, false))),
        PostHookDecision::Run
    );
    assert_eq!(
        post_hook_decision(Some(&status(Some(PostHookPlan::NotArmed), true, false))),
        PostHookDecision::NotOwed,
        "a beforeSnapshot-only run stays unowed even if the policy gains afterSnapshot hooks"
    );
    assert_eq!(
        post_hook_decision(Some(&status(Some(PostHookPlan::NotArmed), false, false))),
        PostHookDecision::NotOwed
    );
}

#[test]
fn the_completion_stamp_wins_over_every_plan() {
    for plan in [
        None,
        Some(PostHookPlan::Armed),
        Some(PostHookPlan::NotArmed),
    ] {
        for pre in [false, true] {
            assert_eq!(
                post_hook_decision(Some(&status(plan, pre, true))),
                PostHookDecision::Done,
                "plan={plan:?} pre={pre}"
            );
        }
    }
}

#[test]
fn a_pre_pin_snapshot_is_armed_only_by_its_pre_hook_stamp() {
    // Created by an older controller and still in flight across the upgrade: its
    // quiesce ran, so the resume must still run.
    assert_eq!(
        post_hook_decision(Some(&status(None, true, false))),
        PostHookDecision::Run
    );
    // No beforeSnapshot stamp: nothing proves the run was launched with hooks.
    assert_eq!(
        post_hook_decision(Some(&status(None, false, false))),
        PostHookDecision::NotOwed
    );
}

#[test]
fn the_plan_parses_the_cluster_way_and_round_trips() {
    let s: SnapshotStatus = from_yaml(
        r#"
hooks:
  postPlan: Armed
  preCompletedAt: "2026-12-04T09:00:00Z"
"#,
    );
    let h = s.hooks.as_ref().expect("hooks");
    assert_eq!(h.post_plan, Some(PostHookPlan::Armed));
    assert_eq!(post_hook_decision(Some(h)), PostHookDecision::Run);
    let wire = serde_json::to_value(&s).expect("serialize");
    assert_eq!(wire["hooks"]["postPlan"], "Armed");
    let not_armed = serde_json::to_value(PostHookPlan::NotArmed).expect("serialize");
    assert_eq!(not_armed, "NotArmed");
}
