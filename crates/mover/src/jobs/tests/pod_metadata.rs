//! `moverDefaults.podLabels` / `podAnnotations` passthrough (M6).

use super::*;

// --- moverDefaults.podLabels / podAnnotations passthrough (M6) ---------

fn map(pairs: &[(&str, &str)]) -> BTreeMap<String, String> {
    pairs
        .iter()
        .map(|(k, v)| (k.to_string(), v.to_string()))
        .collect()
}

fn job_labels(job: &Job) -> BTreeMap<String, String> {
    job.metadata.labels.clone().unwrap_or_default()
}

fn pod_meta(job: &Job) -> ObjectMeta {
    job.spec
        .as_ref()
        .unwrap()
        .template
        .metadata
        .clone()
        .expect("pod template metadata")
}

#[test]
fn pod_labels_land_on_both_the_pod_template_and_the_job() {
    // A Kueue `queue-name` has to reach the pod (the scheduler reads it)
    // AND the Job (`kubectl get jobs -l ...`, Job-level controllers).
    let ws = sample_work_spec();
    let mut i = inputs(&ws, JobLimits::default());
    i.pod_labels = Some(map(&[
        ("kueue.x-k8s.io/queue-name", "backups"),
        ("team", "platform"),
    ]));
    let job = build_job(&i).unwrap();

    for (where_, labels) in [
        ("Job", job_labels(&job)),
        ("pod", pod_meta(&job).labels.unwrap()),
    ] {
        assert_eq!(
            labels.get("kueue.x-k8s.io/queue-name").map(String::as_str),
            Some("backups"),
            "{where_}"
        );
        assert_eq!(
            labels.get("team").map(String::as_str),
            Some("platform"),
            "{where_}"
        );
        // kopiur's own labels are still there, unharmed.
        assert_eq!(
            labels
                .get("kopiur.home-operations.com/origin")
                .map(String::as_str),
            Some("scheduled"),
            "{where_}"
        );
        assert_eq!(
            labels
                .get(kopiur_api::consts::MANAGED_BY_LABEL)
                .map(String::as_str),
            Some(kopiur_api::consts::MANAGED_BY_VALUE),
            "{where_}"
        );
    }
}

#[test]
fn a_kopiur_managed_label_wins_over_a_colliding_pod_label() {
    // Defense in depth behind the admission rejection: the controller LISTs,
    // counts and reaps movers by these selectors, so a user value must never
    // be able to overwrite one — even from a stored/skew CR.
    let ws = sample_work_spec();
    let mut i = inputs(&ws, JobLimits::default());
    i.pod_labels = Some(map(&[
        ("kopiur.home-operations.com/origin", "hijacked"),
        (kopiur_api::consts::MANAGED_BY_LABEL, "not-kopiur"),
    ]));
    let job = build_job(&i).unwrap();
    for labels in [job_labels(&job), pod_meta(&job).labels.unwrap()] {
        assert_eq!(
            labels
                .get("kopiur.home-operations.com/origin")
                .map(String::as_str),
            Some("scheduled"),
        );
        assert_eq!(
            labels
                .get(kopiur_api::consts::MANAGED_BY_LABEL)
                .map(String::as_str),
            Some(kopiur_api::consts::MANAGED_BY_VALUE),
        );
    }
}

#[test]
fn pod_annotations_land_on_the_pod_template_only() {
    // Pod-only on purpose: a mesh webhook reads the POD, and an injected
    // sidecar that never exits would keep the batch Job running forever.
    // The Job's own annotations stay exactly `inputs.annotations`.
    let ws = sample_work_spec();
    let mut i = inputs(&ws, JobLimits::default());
    i.annotations = map(&[("kopiur.home-operations.com/slot", "2026-01-01T00:00:00Z")]);
    i.pod_annotations = Some(map(&[("sidecar.istio.io/inject", "false")]));
    let job = build_job(&i).unwrap();

    assert_eq!(
        pod_meta(&job).annotations.unwrap(),
        map(&[("sidecar.istio.io/inject", "false")]),
    );
    assert_eq!(
        job.metadata.annotations.unwrap(),
        map(&[("kopiur.home-operations.com/slot", "2026-01-01T00:00:00Z")]),
        "podAnnotations must NOT be mirrored onto the Job",
    );
}

#[test]
fn absent_pod_metadata_renders_a_byte_identical_job() {
    // Regression pin for the empty-stays-unset discipline: adding these two
    // fields must not perturb a single existing mover Job. `None` and an
    // EMPTY map both have to serialize exactly like the pre-M6 build.
    let ws = sample_work_spec();
    let baseline =
        serde_json::to_string(&build_job(&inputs(&ws, JobLimits::default())).unwrap()).unwrap();

    let mut empty = inputs(&ws, JobLimits::default());
    empty.pod_labels = Some(BTreeMap::new());
    empty.pod_annotations = Some(BTreeMap::new());
    assert_eq!(
        serde_json::to_string(&build_job(&empty).unwrap()).unwrap(),
        baseline,
        "an empty map must not differ from None",
    );

    // And specifically: the pod template carries NO `annotations` key at all
    // (not `annotations: {}`, which would churn a server-side apply).
    let job = build_job(&inputs(&ws, JobLimits::default())).unwrap();
    assert!(pod_meta(&job).annotations.is_none());
    let v: serde_json::Value = serde_json::to_value(&job).unwrap();
    assert!(
        v["spec"]["template"]["metadata"]
            .get("annotations")
            .is_none(),
        "{}",
        v["spec"]["template"]["metadata"],
    );
}

#[test]
fn the_result_config_map_does_not_take_pod_labels() {
    // `podLabels` are POD metadata. The bootstrap result ConfigMap is not a
    // pod, and its labels are what the controller reads it back by.
    let ws = sample_work_spec();
    let mut i = inputs(&ws, JobLimits::default());
    i.result_configmap = Some("nas-bootstrap-result");
    i.pod_labels = Some(map(&[("team", "platform")]));
    let cm = build_result_config_map(&i);
    assert!(!cm.metadata.labels.unwrap().contains_key("team"));
}
