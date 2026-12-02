// --- resource requests <= limits (kube_quantity comparison) ---
use super::*;
use k8s_openapi::apimachinery::pkg::api::resource::Quantity;

fn resources(reqs: &[(&str, &str)], lims: &[(&str, &str)]) -> ResourceRequirements {
    let map = |kv: &[(&str, &str)]| {
        let m: BTreeMap<String, Quantity> = kv
            .iter()
            .map(|(k, v)| (k.to_string(), Quantity(v.to_string())))
            .collect();
        if m.is_empty() { None } else { Some(m) }
    };
    ResourceRequirements {
        requests: map(reqs),
        limits: map(lims),
        claims: None,
    }
}

#[test]
fn request_exceeding_limit_is_rejected_across_units() {
    // 1Gi request vs 512Mi limit — the comparison must span binary suffixes.
    let r = resources(&[("memory", "1Gi")], &[("memory", "512Mi")]);
    let err = validate_resources(&r, "SnapshotPolicy mover").unwrap_err();
    match err {
        ValidationError::InvalidFieldValue { field, reason } => {
            assert!(field.contains("resources.requests.memory"), "{field}");
            assert!(reason.contains("exceeds limit"), "{reason}");
        }
        other => panic!("expected InvalidFieldValue, got {other:?}"),
    }
}

#[test]
fn cpu_millicpu_vs_whole_is_compared_correctly() {
    // 2 (cores) request vs 500m limit → request exceeds.
    assert!(validate_resources(&resources(&[("cpu", "2")], &[("cpu", "500m")]), "m").is_err());
    // 250m request vs 1 limit → fine.
    assert!(validate_resources(&resources(&[("cpu", "250m")], &[("cpu", "1")]), "m").is_ok());
}

#[test]
fn request_within_limit_is_ok() {
    let r = resources(&[("memory", "256Mi")], &[("memory", "512Mi")]);
    assert!(validate_resources(&r, "m").is_ok());
}

#[test]
fn missing_limit_for_a_request_is_not_flagged() {
    // requests without a matching limit is valid (the limit is "unbounded").
    let r = resources(&[("memory", "1Gi")], &[("cpu", "1")]);
    assert!(validate_resources(&r, "m").is_ok());
}

#[test]
fn unparseable_quantity_is_skipped_never_a_false_reject() {
    // Best-effort: a garbage quantity must not cause a (wrong) rejection.
    let r = resources(&[("memory", "not-a-quantity")], &[("memory", "512Mi")]);
    assert!(validate_resources(&r, "m").is_ok());
}
