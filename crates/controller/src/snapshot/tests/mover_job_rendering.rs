use super::*;

/// #552: a `privilegedMode: true` root mover's rendered container must actually carry the
/// capabilities that let root bypass permission checks — added on top of `drop: [ALL]` —
/// or it is uid 0 with no power over a `0660` file owned by someone else. Pinned through
/// the same `resolve_mover` → `with_privileged_mode` → `build_job` path the backup and
/// restore reconcilers take.
#[test]
fn privileged_mode_root_mover_job_carries_the_operation_capabilities() {
    use k8s_openapi::api::core::v1::SecurityContext;
    use kopiur_api::common::MoverOperation;
    let root = SecurityContext {
        run_as_user: Some(0),
        run_as_non_root: Some(false),
        ..Default::default()
    };
    let cases: [(MoverOperation, Option<bool>, &[&str]); 4] = [
        (MoverOperation::Backup, Some(true), &["DAC_OVERRIDE"]),
        (
            MoverOperation::Restore,
            Some(true),
            &["CHOWN", "DAC_OVERRIDE", "FOWNER", "FSETID"],
        ),
        (MoverOperation::Backup, None, &[]),
        (MoverOperation::Restore, None, &[]),
    ];
    for (op, privileged_mode, want) in cases {
        let resolved = kopiur_api::common::resolve_mover(None, Some(&root), None, None, None, None)
            .with_privileged_mode(privileged_mode, op);
        let job = render_mover_job(BTreeMap::new(), &resolved);
        let sc = job
            .spec
            .as_ref()
            .expect("spec")
            .template
            .spec
            .as_ref()
            .expect("pod spec")
            .containers[0]
            .security_context
            .clone()
            .expect("container securityContext");
        assert_eq!(sc.run_as_user, Some(0), "{op:?}");
        assert_eq!(sc.run_as_non_root, Some(false), "{op:?}");
        let caps = sc.capabilities.expect("capabilities");
        assert_eq!(caps.drop, Some(vec!["ALL".to_string()]), "{op:?}");
        let added = caps.add.unwrap_or_default();
        assert_eq!(
            added,
            want.iter().map(|c| c.to_string()).collect::<Vec<_>>(),
            "{op:?} {privileged_mode:?}"
        );
    }
}

/// #552 follow-up: `privilegedMode` with no pinned UID renders exactly the hardened
/// non-root Job it would without `privilegedMode` — no capabilities, no `runAsUser`,
/// `runAsNonRoot: true` kept.
#[test]
fn privileged_mode_without_a_uid_renders_the_unprivileged_container() {
    use kopiur_api::common::MoverOperation;
    for op in [MoverOperation::Backup, MoverOperation::Restore] {
        let plain = kopiur_api::common::resolve_mover(None, None, None, None, None, None);
        let privileged = plain.clone().with_privileged_mode(Some(true), op);
        let sc_of = |r: &kopiur_api::common::ResolvedMover| {
            render_mover_job(BTreeMap::new(), r)
                .spec
                .expect("spec")
                .template
                .spec
                .expect("pod spec")
                .containers[0]
                .security_context
                .clone()
                .expect("container securityContext")
        };
        let sc = sc_of(&privileged);
        assert_eq!(sc, sc_of(&plain), "{op:?}");
        assert_eq!(sc.run_as_user, None, "{op:?}");
        assert_eq!(sc.run_as_non_root, Some(true), "{op:?}");
        assert!(
            sc.capabilities
                .and_then(|c| c.add)
                .unwrap_or_default()
                .is_empty(),
            "{op:?}"
        );
    }
}

/// The one repository every pool-label assertion below is keyed to, in the
/// NORMALIZED form `ResolvedRepository::repository_ref` produces.
fn pool_repo_ref() -> kopiur_api::common::RepositoryRef {
    resolved_s3_repo().repository_ref()
}

// --- POOL LABEL: presence on the backup site, absence on excluded sites ----
//
// These render each reconciler's OWN label builder (`backup_job_labels`,
// `batch_job_labels`, `maintenance_job_labels` — the exact functions the
// reconcilers call) through the real `build_job`, so the assertion is about
// the Job a reconciler actually produces, not about `pool::repo_pool_label`
// in isolation.

#[test]
fn a_rendered_backup_job_carries_the_pool_label_on_both_job_and_pod() {
    use kopiur_api::consts::REPO_POOL_LABEL;

    let repo_ref = pool_repo_ref();
    let cfg = config_with_source(
        "media",
        kopiur_api::snapshot_policy::Source {
            pvc: None,
            pvc_selector: None,
            nfs: Some(kopiur_api::backend::NfsVolume {
                server: "expanse.internal".into(),
                path: "/mnt/eros/Media".into(),
            }),
            source_path_override: None,
            source_path_strategy: None,
            ..Default::default()
        },
    );
    let labels = backup_job_labels(&cfg, Origin::Scheduled, &repo_ref);
    let resolved_mover = kopiur_api::common::resolve_mover(None, None, None, None, None, None);
    let job = render_mover_job(labels, &resolved_mover);

    let expected = crate::naming::repo_label(&repo_ref);
    assert_eq!(
        rendered_labels(&job)
            .get(REPO_POOL_LABEL)
            .map(String::as_str),
        Some(expected.as_str()),
        "the backup Job must be countable in its repository's pool",
    );
    assert_eq!(
        rendered_pod_labels(&job)
            .get(REPO_POOL_LABEL)
            .map(String::as_str),
        Some(expected.as_str()),
        "...and so must its pod",
    );
    // The value is the RESOLVED repository's hash, not a raw-spec-ref hash: a
    // `namespace: None` ref would land this run in a pool of its own.
    let denormalized = kopiur_api::common::RepositoryRef {
        namespace: None,
        ..repo_ref.clone()
    };
    assert_ne!(expected, crate::naming::repo_label(&denormalized));
}

#[test]
fn a_rendered_snapdel_batch_job_carries_no_pool_label() {
    use kopiur_api::consts::REPO_POOL_LABEL;

    let repo_ref = pool_repo_ref();
    let labels = batch_job_labels(&repo_ref);
    let resolved_mover = kopiur_api::common::resolve_mover(None, None, None, None, None, None);
    let job = render_mover_job(labels, &resolved_mover);

    assert!(
        !rendered_labels(&job).contains_key(REPO_POOL_LABEL),
        "a batch delete must not compete with backups for the pool: {:?}",
        rendered_labels(&job),
    );
    assert!(!rendered_pod_labels(&job).contains_key(REPO_POOL_LABEL));
    // It DOES carry the repo hash under its own key — the two labels share a
    // value shape, so this pins that they are not the same label.
    assert_eq!(
        rendered_labels(&job)
            .get(crate::consts::DELETE_REPO_LABEL)
            .map(String::as_str),
        Some(crate::naming::repo_label(&repo_ref).as_str()),
    );
}

#[test]
fn a_rendered_maintenance_job_carries_no_pool_label() {
    use kopiur_api::consts::REPO_POOL_LABEL;

    // Maintenance is the CURE for an overloaded repository; parking it behind a
    // saturated backup pool would make a struggling repo unmaintainable.
    let labels = crate::maintenance::maintenance_job_labels("nas-maint");
    let resolved_mover = kopiur_api::common::resolve_mover(None, None, None, None, None, None);
    let job = render_mover_job(labels, &resolved_mover);

    assert!(
        !rendered_labels(&job).contains_key(REPO_POOL_LABEL),
        "{:?}",
        rendered_labels(&job),
    );
    assert!(!rendered_pod_labels(&job).contains_key(REPO_POOL_LABEL));
}

#[test]
fn backup_mover_defaults_pod_metadata_reaches_the_pod_template() {
    use kopiur_mover::jobs::{JobLimits, MoverJobInputs, build_job};

    // Typed the cluster's way: JSON value -> typed (never YAML straight
    // into a typed value; see CLAUDE.md).
    let defaults: kopiur_api::common::MoverDefaults = serde_json::from_value(serde_json::json!({
        "podLabels": { "kueue.x-k8s.io/queue-name": "backups" },
        "podAnnotations": { "sidecar.istio.io/inject": "false" },
    }))
    .expect("valid moverDefaults");
    // Exactly what `build_backup_run` calls (recipe layers absent here).
    let resolved_mover =
        kopiur_api::common::resolve_mover(Some(&defaults), None, None, None, None, None);

    // ... and exactly the two fields the backup site threads into the Job build.
    let ws = sample_backup_work_spec();
    let job = build_job(&MoverJobInputs {
        name: "db-1",
        namespace: "prod",
        owner: kopiur_mover::jobs::owner_ref("Snapshot", "db-1", "uid-1"),
        work_spec: &ws,
        image: "ghcr.io/kopiur/mover:test",
        image_pull_policy: None,
        image_pull_secrets: &[],
        limits: JobLimits::default(),
        resources: resolved_mover.resources.clone(),
        security_context: resolved_mover.security_context.clone(),
        pod_security_context: resolved_mover.pod_security_context.clone(),
        node_selector: resolved_mover.node_selector.clone(),
        tolerations: resolved_mover.tolerations.clone(),
        affinity: resolved_mover.affinity.clone(),
        pod_labels: resolved_mover.pod_labels.clone(),
        pod_annotations: resolved_mover.pod_annotations.clone(),
        labels: BTreeMap::new(),
        source_volume: None,
        repo_volume: None,
        creds_secrets: Vec::new(),
        result_configmap: None,
        service_account: None,
        passthrough_env: Vec::new(),
        extra_env: Vec::new(),
        annotations: BTreeMap::new(),
        cache_volume: Default::default(),
        scratch_volume: None,
        readiness_exec: None,
    })
    .expect("the Job builds");

    let pod_meta = job
        .spec
        .as_ref()
        .expect("spec")
        .template
        .metadata
        .as_ref()
        .expect("pod template metadata");
    assert_eq!(
        pod_meta
            .labels
            .as_ref()
            .and_then(|l| l.get("kueue.x-k8s.io/queue-name"))
            .map(String::as_str),
        Some("backups"),
        "moverDefaults.podLabels must reach the mover POD",
    );
    assert_eq!(
        job.metadata
            .labels
            .as_ref()
            .and_then(|l| l.get("kueue.x-k8s.io/queue-name"))
            .map(String::as_str),
        Some("backups"),
        "...and the Job, so a Job-level controller can select it",
    );
    assert_eq!(
        pod_meta
            .annotations
            .as_ref()
            .and_then(|a| a.get("sidecar.istio.io/inject"))
            .map(String::as_str),
        Some("false"),
        "moverDefaults.podAnnotations must reach the mover POD",
    );
    assert!(
        job.metadata.annotations.is_none(),
        "...and must NOT be mirrored onto the Job",
    );
}
