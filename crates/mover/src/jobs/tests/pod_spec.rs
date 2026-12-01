//! Pod-level wiring: image pull secrets, the readiness exec probe, and the
//! service account.

use super::*;

#[test]
fn image_pull_secrets_reach_the_mover_pod_and_are_absent_when_empty() {
    // #579: the chart's imagePullSecrets never reached mover pods, so a
    // mover image in a private registry failed every Job with ErrImagePull.
    let ws = sample_work_spec();
    let job = build_job(&inputs(&ws, JobLimits::default())).unwrap();
    assert_eq!(
        job.spec.unwrap().template.spec.unwrap().image_pull_secrets,
        None,
        "no pull secrets configured → no imagePullSecrets key (unchanged output)"
    );

    let secrets = parse_image_pull_secrets("regcred,mirror-creds");
    let mut i = inputs(&ws, JobLimits::default());
    i.image_pull_secrets = &secrets;
    let job = build_job(&i).unwrap();
    let names: Vec<String> = job
        .spec
        .unwrap()
        .template
        .spec
        .unwrap()
        .image_pull_secrets
        .expect("imagePullSecrets rendered")
        .into_iter()
        .map(|r| r.name)
        .collect();
    assert_eq!(names, vec!["regcred", "mirror-creds"]);
}

#[test]
fn image_pull_secret_names_are_trimmed_deduped_and_ordered() {
    let names = |raw: &str| -> Vec<String> {
        parse_image_pull_secrets(raw)
            .into_iter()
            .map(|r| r.name)
            .collect()
    };
    assert_eq!(names(""), Vec::<String>::new());
    assert_eq!(names(" , ,"), Vec::<String>::new());
    assert_eq!(names("a"), vec!["a"]);
    assert_eq!(names(" b , a,,b, c "), vec!["b", "a", "c"]);
    assert_eq!(image_pull_secrets_field(&[]), None);
}

#[test]
fn readiness_exec_renders_a_probe_only_when_set() {
    // Default (every operator mover): no probe — a batch Job is "done", not "ready".
    let ws = sample_work_spec();
    let job = build_job(&inputs(&ws, JobLimits::default())).unwrap();
    assert!(
        job.spec.unwrap().template.spec.unwrap().containers[0]
            .readiness_probe
            .is_none(),
        "no readiness_exec input → no readinessProbe"
    );

    // Session pods: the exec probe with the 2s/60-failures budget.
    let mut i = inputs(&ws, JobLimits::default());
    i.readiness_exec = Some(vec![
        "/usr/local/bin/kopiur-mover".to_string(),
        "ready".to_string(),
    ]);
    let job = build_job(&i).unwrap();
    let probe = job.spec.unwrap().template.spec.unwrap().containers[0]
        .readiness_probe
        .clone()
        .expect("readinessProbe rendered");
    assert_eq!(
        probe.exec.unwrap().command.unwrap(),
        vec!["/usr/local/bin/kopiur-mover", "ready"]
    );
    assert_eq!(probe.period_seconds, Some(2));
    assert_eq!(probe.failure_threshold, Some(60));
}

#[test]
fn job_runs_under_the_supplied_service_account() {
    // The mover PATCHes the owning CR's status, so the pod must run as the
    // operator SA, not the namespace `default` SA.
    let ws = sample_work_spec();
    let job = build_job(&inputs(&ws, JobLimits::default())).unwrap();
    let sa = job
        .spec
        .unwrap()
        .template
        .spec
        .unwrap()
        .service_account_name;
    assert_eq!(sa.as_deref(), Some("kopiur-operator"));
}
