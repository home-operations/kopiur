use super::*;

/// A kopiur-managed ConfigMap in `ns` created `age_secs` ago whose data
/// holds exactly `keys`.
fn cm(ns: &str, name: &str, age_secs: i64, keys: &[&str], managed: bool) -> ConfigMap {
    let mut labels = BTreeMap::new();
    if managed {
        labels.insert(MANAGED_BY_LABEL.to_string(), MANAGED_BY_VALUE.to_string());
    }
    ConfigMap {
        metadata: ObjectMeta {
            name: Some(name.to_string()),
            namespace: Some(ns.to_string()),
            labels: Some(labels),
            creation_timestamp: Some(Time(
                k8s_openapi::jiff::Timestamp::from_second(NOW - age_secs).unwrap(),
            )),
            ..Default::default()
        },
        data: Some(
            keys.iter()
                .map(|k| (k.to_string(), "{}".to_string()))
                .collect(),
        ),
        ..Default::default()
    }
}

fn names(picked: &[&ConfigMap]) -> Vec<String> {
    picked.iter().map(|c| c.name_any()).collect()
}

#[test]
fn old_orphaned_work_spec_cm_is_selected() {
    let cms = vec![cm(
        "media",
        "qui-20260708155044",
        2 * HOUR,
        &[WORK_SPEC_FILE],
        true,
    )];
    let picked = sweep_candidates(&cms, &HashSet::new(), HOUR, NOW);
    assert_eq!(names(&picked), vec!["qui-20260708155044"]);
}

#[test]
fn young_cm_is_skipped_until_min_age() {
    // Closes the ConfigMap-applied-before-Job window: a freshly-applied
    // work-spec whose Job hasn't landed yet must never be reaped.
    let cms = vec![cm("media", "qui-fresh", HOUR - 1, &[WORK_SPEC_FILE], true)];
    assert!(sweep_candidates(&cms, &HashSet::new(), HOUR, NOW).is_empty());
}

#[test]
fn cm_with_live_same_named_job_is_skipped() {
    let cms = vec![cm(
        "media",
        "qui-running",
        2 * HOUR,
        &[WORK_SPEC_FILE],
        true,
    )];
    let live: HashSet<_> = [("media".to_string(), "qui-running".to_string())].into();
    assert!(sweep_candidates(&cms, &live, HOUR, NOW).is_empty());
}

#[test]
fn job_in_another_namespace_does_not_shield_a_same_named_cm() {
    // The live-Job guard keys on (namespace, name) — a Job named like the
    // ConfigMap but in a different namespace is a different run.
    let cms = vec![cm("media", "qui-x", 2 * HOUR, &[WORK_SPEC_FILE], true)];
    let live: HashSet<_> = [("automation".to_string(), "qui-x".to_string())].into();
    assert_eq!(
        names(&sweep_candidates(&cms, &live, HOUR, NOW)),
        vec!["qui-x"]
    );
}

#[test]
fn non_work_spec_managed_cm_is_never_selected() {
    // kopiur manages other ConfigMaps (dashboards, …) under the same
    // label; only the work-spec data key marks a sweep target.
    let cms = vec![cm("media", "other", 2 * HOUR, &["dashboard.json"], true)];
    assert!(sweep_candidates(&cms, &HashSet::new(), HOUR, NOW).is_empty());
}

#[test]
fn bootstrap_result_cm_is_never_selected() {
    // The bootstrap/probe flow PATCHes result.json INTO its work-spec
    // ConfigMap and reads it back after the Job is gone — sweeping it
    // would make a completed bootstrap look result-less.
    let cms = vec![cm(
        "kopiur-system",
        "repo-discovery",
        2 * HOUR,
        &[WORK_SPEC_FILE, RESULT_CONFIGMAP_KEY],
        true,
    )];
    assert!(sweep_candidates(&cms, &HashSet::new(), HOUR, NOW).is_empty());
}

#[test]
fn unmanaged_cm_is_never_selected() {
    // Defense in depth: the server-side label selector already filters,
    // but the kernel re-checks so it is safe against an unfiltered list.
    let cms = vec![cm("media", "user-cm", 2 * HOUR, &[WORK_SPEC_FILE], false)];
    assert!(sweep_candidates(&cms, &HashSet::new(), HOUR, NOW).is_empty());
}
