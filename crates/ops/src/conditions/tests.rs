use super::*;
use k8s_openapi::apimachinery::pkg::apis::meta::v1::Time;

fn condition(type_: &str, status: &str, at: &str) -> Condition {
    Condition {
        type_: type_.into(),
        status: status.into(),
        reason: "Reason".into(),
        message: String::new(),
        last_transition_time: Time(at.parse().unwrap()),
        observed_generation: None,
    }
}

#[test]
fn the_newest_failure_marker_dates_it() {
    let at = failing_since(&[
        condition("Ready", "False", "2026-06-11T12:00:00Z"),
        condition("Stalled", "True", "2026-06-11T13:00:00Z"),
    ]);
    assert_eq!(at.unwrap().to_rfc3339(), "2026-06-11T13:00:00+00:00");
}

#[test]
fn a_healthy_object_is_undated() {
    assert_eq!(
        failing_since(&[
            condition("Ready", "True", "2026-06-11T12:00:00Z"),
            condition("Stalled", "False", "2026-06-11T13:00:00Z"),
            condition("Reconciling", "True", "2026-06-11T14:00:00Z"),
        ]),
        None
    );
    assert_eq!(failing_since(&[]), None);
}
