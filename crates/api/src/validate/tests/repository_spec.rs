use super::*;
use crate::error::{IdentityError, RepositoryError, ScheduleError};

// --- validate_repository_maintenance / validate_repository ---

fn repo_spec_with_maintenance(m: Option<RepositoryMaintenanceSpec>) -> RepositorySpec {
    use crate::backend::{Backend, FilesystemBackend};
    use crate::common::{Encryption, SecretKeyRef};
    RepositorySpec {
        backend: Backend::Filesystem(FilesystemBackend {
            path: "/repo".into(),
            volume: None,
        }),
        encryption: Some(Encryption {
            password_secret_ref: SecretKeyRef {
                name: "s".into(),
                namespace: None,
                key: None,
            },
        }),
        create: None,
        seed: None,
        bootstrap: None,
        mover_defaults: None,
        schedule_defaults: None,
        catalog: None,
        identity_defaults: None,
        server: None,
        maintenance: m,
        on_namespace_delete: Default::default(),
        mode: Default::default(),
        suspend: false,
        health: None,
        parameters: None,
        deletion_protection: None,
        concurrency: None,
    }
}

#[test]
fn repository_default_managed_maintenance_is_valid() {
    // Absent `maintenance` (default-on) and an empty block both pass.
    assert!(validate_repository(&repo_spec_with_maintenance(None)).is_empty());
    assert!(
        validate_repository(&repo_spec_with_maintenance(Some(
            RepositoryMaintenanceSpec::default()
        )))
        .is_empty()
    );
}

#[test]
fn repository_maintenance_namespace_rejected_on_namespaced_repo() {
    let m = RepositoryMaintenanceSpec {
        namespace: Some("kopia-system".into()),
        ..Default::default()
    };
    let errs = validate_repository(&repo_spec_with_maintenance(Some(m)));
    assert_eq!(
        errs,
        vec![
            RepositoryError::MaintenanceNamespaceOnNamespacedRepo {
                namespace: "kopia-system".into()
            }
            .into()
        ]
    );
}

#[test]
fn repository_maintenance_namespace_allowed_on_cluster_repo() {
    let m = RepositoryMaintenanceSpec {
        namespace: Some("kopia-system".into()),
        ..Default::default()
    };
    // cluster_scoped = true: the namespace field is the placement selector.
    assert!(validate_repository_maintenance(&m, true).is_empty());
}

#[test]
fn repository_maintenance_bad_override_cron_is_rejected() {
    use crate::common::CronSpec;
    use crate::maintenance::MaintenanceSchedule;
    let m = RepositoryMaintenanceSpec {
        schedule: Some(MaintenanceSchedule {
            quick: CronSpec {
                cron: "totally bad".into(),
                jitter: None,
                timezone: None,
            },
            full: CronSpec {
                cron: "0 3 * * *".into(),
                jitter: None,
                timezone: None,
            },
            timezone: None,
        }),
        ..Default::default()
    };
    let errs = validate_repository_maintenance(&m, false);
    assert!(errs.iter().any(|e| matches!(
        e,
        ValidationError::Schedule(ScheduleError::InvalidCron { .. })
    )));
}

#[test]
fn cluster_repository_rejects_all_false() {
    use crate::backend::{Backend, FilesystemBackend};
    use crate::common::{Encryption, SecretKeyRef};
    let spec = ClusterRepositorySpec {
        backend: Backend::Filesystem(FilesystemBackend {
            path: "/r".into(),
            volume: None,
        }),
        encryption: Some(Encryption {
            password_secret_ref: SecretKeyRef {
                name: "s".into(),
                namespace: Some("kopia-system".into()),
                key: None,
            },
        }),
        create: None,
        seed: None,
        bootstrap: None,
        mover_defaults: None,
        schedule_defaults: None,
        catalog: None,
        server: None,
        allowed_namespaces: AllowedNamespaces::All(false),
        identity_defaults: None,
        maintenance: None,
        on_namespace_delete: Default::default(),
        mode: Default::default(),
        suspend: false,
        health: None,
        parameters: None,
        deletion_protection: None,
        concurrency: None,
        credential_projection: None,
        execution: None,
    };
    assert!(!validate_cluster_repository(&spec).is_empty());
}

#[test]
fn cluster_repository_rejects_bad_identity_expr() {
    use crate::backend::{Backend, FilesystemBackend};
    use crate::common::IdentityDefaults;
    use crate::common::{Encryption, SecretKeyRef};
    let spec = ClusterRepositorySpec {
        backend: Backend::Filesystem(FilesystemBackend {
            path: "/r".into(),
            volume: None,
        }),
        encryption: Some(Encryption {
            password_secret_ref: SecretKeyRef {
                name: "s".into(),
                namespace: Some("kopia-system".into()),
                key: None,
            },
        }),
        create: None,
        seed: None,
        bootstrap: None,
        mover_defaults: None,
        schedule_defaults: None,
        catalog: None,
        server: None,
        allowed_namespaces: AllowedNamespaces::All(true),
        // `namspace` is an out-of-scope typo → rejected at admission (ADR-0004 §5).
        identity_defaults: Some(IdentityDefaults {
            cluster: None,
            hostname_expr: Some("namspace".into()),
            username_expr: None,
        }),
        maintenance: None,
        on_namespace_delete: Default::default(),
        mode: Default::default(),
        suspend: false,
        health: None,
        parameters: None,
        deletion_protection: None,
        concurrency: None,
        credential_projection: None,
        execution: None,
    };
    let errs = validate_cluster_repository(&spec);
    assert!(
        errs.iter().any(|e| matches!(
            e,
            ValidationError::Identity(IdentityError::IdentityExprEval { .. })
        )),
        "expected IdentityExprEval, got {errs:?}"
    );
}

// --- scheduleDefaults.timezone (GitHub #174 item 3) ---

#[test]
fn repository_rejects_bad_schedule_defaults_timezone() {
    let repo: RepositorySpec = crate::testutil::from_yaml(
        r#"
backend:
  filesystem:
    path: /repo
encryption:
  passwordSecretRef:
    name: creds
scheduleDefaults:
  timezone: America/Chicgo
"#,
    );
    let errs = validate_repository(&repo);
    assert!(
        errs.iter().any(|e| matches!(
            e,
            ValidationError::Schedule(ScheduleError::InvalidTimezone { .. })
        )),
        "a typo'd scheduleDefaults.timezone must be rejected at admission: {errs:?}"
    );
}

#[test]
fn repository_accepts_valid_schedule_defaults_timezone() {
    let repo: RepositorySpec = crate::testutil::from_yaml(
        r#"
backend:
  filesystem:
    path: /repo
encryption:
  passwordSecretRef:
    name: creds
scheduleDefaults:
  timezone: America/New_York
"#,
    );
    assert!(validate_repository(&repo).is_empty());
}

#[test]
fn cluster_repository_rejects_bad_schedule_defaults_timezone() {
    let crepo: ClusterRepositorySpec = crate::testutil::from_yaml(
        r#"
backend:
  filesystem:
    path: /repo
encryption:
  passwordSecretRef:
    name: creds
    namespace: kopiur-system
allowedNamespaces:
  all: true
scheduleDefaults:
  timezone: America/Chicgo
"#,
    );
    let errs = validate_cluster_repository(&crepo);
    assert!(
        errs.iter().any(|e| matches!(
            e,
            ValidationError::Schedule(ScheduleError::InvalidTimezone { .. })
        )),
        "a typo'd scheduleDefaults.timezone must be rejected at admission: {errs:?}"
    );
}

#[test]
fn cluster_repository_accepts_valid_schedule_defaults_timezone() {
    let crepo: ClusterRepositorySpec = crate::testutil::from_yaml(
        r#"
backend:
  filesystem:
    path: /repo
encryption:
  passwordSecretRef:
    name: creds
    namespace: kopiur-system
allowedNamespaces:
  all: true
scheduleDefaults:
  timezone: America/New_York
"#,
    );
    assert!(validate_cluster_repository(&crepo).is_empty());
}

/// M6: each `ownership.ownerAliases` entry gets the kopia identity shape rule
/// (it becomes an identity hostname via `kopia_lease_identity`); `owner`
/// itself is deliberately NOT tightened (stored pre-M6 CRs may carry strings
/// the lease sanitizer already handles — a new rejection would hard-stop a
/// working Maintenance on its next defensive re-validation).
#[test]
fn maintenance_owner_aliases_are_shape_validated_but_owner_is_not_tightened() {
    use crate::maintenance::{MaintenanceSpec, Ownership};

    let spec = |owner: &str, aliases: Vec<String>| MaintenanceSpec {
        repository: repo_ref(RepositoryKind::Repository, None),
        schedule: crate::maintenance::default_maintenance_schedule(),
        ownership: Ownership {
            owner: owner.into(),
            owner_aliases: aliases,
            takeover_policy: Default::default(),
        },
        mover: None,
        failure_policy: None,
        credential_projection: None,
        readiness: None,
    };

    // Well-formed aliases (lease strings) pass.
    assert!(
        validate_maintenance(&spec(
            "kopiur/east/prod/nas",
            vec!["kopiur/prod/nas".into()]
        ))
        .is_empty()
    );

    // An alias with an identity delimiter is rejected, naming the entry.
    let errs = validate_maintenance(&spec(
        "kopiur/east/prod/nas",
        vec!["kopiur/prod/nas".into(), "bad@alias".into()],
    ));
    assert_eq!(errs.len(), 1, "{errs:?}");
    let msg = errs[0].to_string();
    assert!(msg.contains("ownerAliases[1]"), "{msg}");
    assert!(msg.contains('@'), "{msg}");

    // A legacy hand-authored owner with an '@' is still accepted (no stored-CR
    // regression) — the lease sanitizer collapses it safely at run time.
    assert!(validate_maintenance(&spec("admin@legacy-host", Vec::new())).is_empty());
}

/// #477: a delete-Job cap of 0 would never delete anything, and there is no
/// "unlimited" spelling (unlimited is the herd #477 describes). Omit the
/// field for the default of 1.
#[test]
fn repository_concurrency_rejects_a_zero_delete_job_cap() {
    use crate::common::ConcurrencySpec;
    let zero = ConcurrencySpec {
        max_concurrent_delete_jobs: Some(0),
        ..Default::default()
    };
    let errs = validate_repository_concurrency(Some(&zero), "ClusterRepository");
    assert_eq!(errs.len(), 1, "{errs:?}");
    let msg = errs[0].to_string();
    assert!(
        msg.contains("ClusterRepository spec.concurrency.maxConcurrentDeleteJobs"),
        "{msg}"
    );
    assert!(msg.contains("at least 1"), "{msg}");

    let two = ConcurrencySpec {
        max_concurrent_delete_jobs: Some(2),
        ..Default::default()
    };
    assert!(validate_repository_concurrency(Some(&two), "Repository").is_empty());
    assert!(validate_repository_concurrency(None, "Repository").is_empty());
    // maxConcurrentJobs keeps its own meaning: 0 is "unlimited", not an error.
    let pool_zero = ConcurrencySpec {
        max_concurrent_jobs: Some(0),
        ..Default::default()
    };
    assert!(validate_repository_concurrency(Some(&pool_zero), "Repository").is_empty());
}

/// #892: every `maxConcurrentVerifyJobs` value is meaningful — `0` is the
/// documented "unlimited" opt-out, not an error, and any positive value is a
/// cap — so admission accepts them all.
#[test]
fn repository_concurrency_accepts_every_verify_job_cap() {
    use crate::common::ConcurrencySpec;
    for n in [0, 1, 4, 64, u32::MAX] {
        let c = ConcurrencySpec {
            max_concurrent_verify_jobs: Some(n),
            ..Default::default()
        };
        assert!(
            validate_repository_concurrency(Some(&c), "Repository").is_empty(),
            "maxConcurrentVerifyJobs: {n} must admit"
        );
    }
}

/// WI-40: both repository aggregates run ONE shared body over the fields the
/// kinds share, so the same bad shared field yields the same error variant for
/// each kind — and any context string names the kind it came from.
#[test]
fn repository_and_cluster_aggregates_agree_on_shared_fields() {
    // (case, extra YAML, the kind-labelled context suffix the error names, if any)
    let bad_fields = [
        (
            "bad hostnameExpr",
            "identityDefaults:\n  hostnameExpr: 'nope +'\n",
            None,
        ),
        (
            "dotted cluster",
            "identityDefaults:\n  cluster: east.prod\n",
            None,
        ),
        ("bad jitter", "scheduleDefaults:\n  jitter: 48h\n", None),
        (
            "bad timezone",
            "scheduleDefaults:\n  timezone: Mars/Olympus\n",
            None,
        ),
        (
            "bad bootstrap failurePolicy",
            "bootstrap:\n  failurePolicy:\n    activeDeadlineSeconds: 0\n",
            Some("spec.bootstrap failurePolicy"),
        ),
        (
            "bad moverDefaults resources",
            "moverDefaults:\n  resources:\n    requests:\n      cpu: '2'\n    limits:\n      cpu: '1'\n",
            Some("moverDefaults resources"),
        ),
    ];
    let base = "backend:\n  filesystem:\n    path: /repo\nencryption:\n  passwordSecretRef:\n    name: s\n";
    for (case, extra, context) in bad_fields {
        let repo: RepositorySpec = crate::testutil::from_yaml(&format!("{base}{extra}"));
        let crepo: ClusterRepositorySpec = crate::testutil::from_yaml(&format!(
            "{base}    namespace: kopiur-system\nallowedNamespaces:\n  all: true\n{extra}"
        ));
        let r = validate_repository(&repo);
        let c = validate_cluster_repository(&crepo);
        assert!(
            !r.is_empty(),
            "{case}: Repository admitted a bad shared field"
        );
        let variants =
            |errs: &[ValidationError]| errs.iter().map(std::mem::discriminant).collect::<Vec<_>>();
        assert_eq!(variants(&r), variants(&c), "{case}: {r:?} vs {c:?}");
        for e in &r {
            assert!(!e.to_string().contains("ClusterRepository"), "{case}: {e}");
        }
        if let Some(suffix) = context {
            let names = |errs: &[ValidationError], label: &str| {
                errs.iter()
                    .any(|e| e.to_string().contains(&format!("{label} {suffix}")))
            };
            assert!(names(&r, "Repository"), "{case}: {r:?}");
            assert!(names(&c, "ClusterRepository"), "{case}: {c:?}");
        }
    }
}
