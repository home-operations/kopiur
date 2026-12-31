use super::*;
use crate::backend::NfsVolume;
use crate::cluster_repository::{AllowedNamespaces, ClusterRepositorySpec};
use crate::common::{
    DeletionPolicy, FailurePolicy, Identity, RepositoryKind, RepositoryMode, RepositoryRef,
    Retention, ScheduleDeletePolicy,
};
use crate::error::ValidationError;
use crate::maintenance::RepositoryMaintenanceSpec;
use crate::repository::{RepositoryHealthSpec, RepositorySpec};
use crate::repository_replication::RepositoryReplicationSpec;
use crate::restore::{RestoreSource, RestoreSpec, RestoreTarget};
use crate::server::{InsecureAuth, ServerAuth, ServerService, ServerSpec, ServiceType};
use crate::snapshot::{Origin, SnapshotSpec};
use crate::snapshot_policy::{Hook, HttpHeader, SnapshotPolicySpec, Source};
use crate::snapshot_replication::SnapshotReplicationSpec;
use crate::snapshot_schedule::SnapshotScheduleSpec;
use k8s_openapi::api::core::v1::ResourceRequirements;
use k8s_openapi::apimachinery::pkg::apis::meta::v1::LabelSelector;
use std::collections::BTreeMap;

mod access_modes_staging;
mod backend;
mod blob_retention;
mod catalog;
mod compound_jitter;
mod cron_schedule;
mod epoch_floors;
mod epoch_parameters;
mod failure_policy_health;
mod hooks;
mod identity;
mod jitter_bounds;
mod kopia_server;
mod kopia_server_url;
mod message_shape;
mod mover_inherit;
mod pod_metadata;
mod policy_aggregate;
mod policy_knobs;
mod readiness_trigger;
mod replication_inherit;
mod repository_immutability;
mod repository_ref;
mod repository_replication;
mod repository_spec;
mod repository_warnings;
mod resource_invariants;
mod restore;
mod restore_selection;
mod seed;
mod seed_refs_and_knobs;
mod server;
mod snapshot;
mod snapshot_replication;
mod snapshot_replication_bounds;
mod snapshot_tags;
mod source;
mod stream_source;

fn repo_ref(kind: RepositoryKind, ns: Option<&str>) -> RepositoryRef {
    RepositoryRef {
        kind,
        name: "r".to_string(),
        namespace: ns.map(String::from),
    }
}

// --- validate_backend_tls (s3 tls.caBundleRef consistency) ---

fn s3_with_tls(tls: crate::common::TlsConfig) -> crate::backend::Backend {
    use crate::backend::{Backend, S3Backend};
    Backend::S3(S3Backend {
        bucket: "b".into(),
        prefix: None,
        endpoint: Some("https://minio.internal".into()),
        region: None,
        auth: None,
        tls: Some(tls),
    })
}

fn ca_ref(name: Option<&str>, key: Option<&str>) -> crate::common::ConfigMapKeyRef {
    crate::common::ConfigMapKeyRef {
        config_map_name: name.map(str::to_string),
        key: key.map(str::to_string),
    }
}

// --- validate_backend_auth / workload identity ---

fn s3_with_auth(auth: Option<crate::backend::BackendAuth>) -> crate::backend::Backend {
    use crate::backend::{Backend, S3Backend};
    Backend::S3(S3Backend {
        bucket: "b".into(),
        prefix: None,
        endpoint: None,
        region: None,
        auth,
        tls: None,
    })
}

/// The same backend as a [`crate::backend::DirectBackend`].
fn direct(backend: &crate::backend::Backend) -> crate::backend::DirectBackend {
    match backend.split() {
        crate::backend::BackendRef::Direct(d) => d,
        crate::backend::BackendRef::Server(s) => panic!("not a storage backend: {s:?}"),
    }
}

fn wi(sa: &str) -> crate::backend::WorkloadIdentity {
    crate::backend::WorkloadIdentity {
        service_account_name: sa.into(),
    }
}

fn secret_ref(name: &str) -> crate::common::SecretRef {
    crate::common::SecretRef {
        name: name.into(),
        namespace: None,
    }
}

// --- validate_restore ---

fn restore_with(source: RestoreSource, repo: Option<RepositoryRef>) -> RestoreSpec {
    use crate::common::ObjectRef;
    RestoreSpec {
        repository: repo,
        source,
        // A benign existing-PVC target (target is required, ADR-0005 §9); the
        // populator-specific rules are exercised in dedicated tests.
        target: RestoreTarget::PvcRef(ObjectRef {
            name: "tgt".into(),
            namespace: None,
        }),
        options: None,
        selection: None,
        policy: None,
        credential_projection: None,
        mover: None,
        failure_policy: None,
    }
}

// --- the `snapshot` inherit variant is restore-only (variant × kind matrix) ---

/// Helper: a `MoverSpec` carrying one `inheritSecurityContextFrom` variant.
fn mover_with_inherit(i: crate::common::InheritSecurityContextFrom) -> crate::common::MoverSpec {
    crate::common::MoverSpec {
        inherit_security_context_from: Some(i),
        ..Default::default()
    }
}

// --- §13(d) RepositoryReplication ---

fn replication_spec(
    source: RepositoryRef,
    dest: crate::backend::Backend,
    cron: &str,
) -> RepositoryReplicationSpec {
    use crate::common::CronSpec;
    RepositoryReplicationSpec {
        source_ref: source,
        destination: direct(&dest),
        schedule: CronSpec {
            cron: cron.into(),
            jitter: None,
            timezone: None,
        },
        mover: None,
        suspend: false,
        sync: None,
    }
}

// --- validate_catalog_bounds ---

fn catalog(v: serde_json::Value) -> crate::common::CatalogBounds {
    serde_json::from_value(v).expect("CatalogBounds parses")
}

// --- #254: source readOnly ------------------------------------------------

/// Parse a SnapshotPolicy spec the way the apiserver would (YAML → Value → typed),
/// per the repo's testutil rule — never YAML straight into a typed value.
fn policy_yaml(body: &str) -> SnapshotPolicySpec {
    crate::testutil::from_yaml(body)
}

// --- #258: spec.parameters.epoch ------------------------------------------

fn repo_yaml(body: &str) -> RepositorySpec {
    crate::testutil::from_yaml(body)
}

const REPO_BASE: &str = "backend: { filesystem: { path: /repo } }\n\
                         encryption: { passwordSecretRef: { name: s, key: KOPIA_PASSWORD } }\n";

// --- validate_snapshot_replication (issue #368) ---

/// Helper: a named `RepositoryRef` (the shared `repo_ref` pins the name to "r",
/// which the self-target tests need to vary).
fn srepl_ref(kind: RepositoryKind, name: &str, ns: Option<&str>) -> RepositoryRef {
    RepositoryRef {
        kind,
        name: name.to_string(),
        namespace: ns.map(String::from),
    }
}

/// Helper: a minimal valid `SnapshotReplicationSpec` the matrix mutates.
fn srepl_spec(source: RepositoryRef, dest: RepositoryRef, cron: &str) -> SnapshotReplicationSpec {
    SnapshotReplicationSpec {
        source_ref: source,
        destination_ref: dest,
        schedule: crate::common::CronSpec {
            cron: cron.into(),
            jitter: None,
            timezone: None,
        },
        selection: None,
        migrate: None,
        pruning: None,
        mover: None,
        credential_projection: None,
        suspend: false,
    }
}

// --- spec.seed (#380) -------------------------------------------------------

/// A namespaced `Repository` on an object-store backend, with `spec.seed`
/// spliced in from the YAML fragment. Built through the cluster's own path
/// (YAML → JSON value → typed) so the externally-tagged `seed.from` union is
/// exercised exactly as admission sees it.
fn repo_with_seed(seed_yaml: &str) -> RepositorySpec {
    crate::testutil::from_yaml(&format!(
        r#"
backend:
  s3:
    bucket: live
    endpoint: s3.local
    auth: {{ secretRef: {{ name: live-creds }} }}
encryption:
  passwordSecretRef: {{ name: live-creds }}
seed:
{seed_yaml}
"#
    ))
}

/// The `ClusterRepository` counterpart of [`repo_with_seed`].
fn cluster_repo_with_seed(seed_yaml: &str) -> ClusterRepositorySpec {
    crate::testutil::from_yaml(&format!(
        r#"
backend:
  s3:
    bucket: live
    endpoint: s3.local
    auth: {{ secretRef: {{ name: live-creds, namespace: kopiur-system }} }}
encryption:
  passwordSecretRef: {{ name: live-creds, namespace: kopiur-system }}
allowedNamespaces: {{ all: true }}
seed:
{seed_yaml}
"#
    ))
}

const BLOB_SEED: &str = r#"  from:
    backend:
      s3:
        bucket: mirror
        endpoint: offsite.example
        auth: { secretRef: { name: mirror-creds } }
"#;

const MIGRATE_SEED: &str = r#"  from:
    repository: { kind: ClusterRepository, name: offsite }
"#;

// === M1: jitter bounds, startingDeadlineSeconds, pod metadata ===============
//
// The load-bearing property under test in this section is the ADMISSION-ONLY
// ratchet: every one of these tightening rules must reject at the webhook AND be
// invisible to the shared aggregate the reconciler re-runs, so a stored CR that
// violates one keeps reconciling instead of hard-stopping. Each rejection test is
// therefore paired with a regression pin proving the aggregate still accepts it.

fn yaml<T: serde::de::DeserializeOwned>(s: &str) -> T {
    crate::testutil::from_yaml(s)
}

// --- SnapshotSchedule: jitter cap + startingDeadlineSeconds ----------------

fn schedule_yaml(extra: &str) -> SnapshotScheduleSpec {
    yaml(&format!(
        "policyRef: {{ name: pg }}\nschedule:\n  cron: \"0 2 * * *\"\n{extra}"
    ))
}
