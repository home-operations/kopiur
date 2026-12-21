use super::*;

use chrono::{DateTime, Utc};
use kube::ResourceExt;

use kopiur_api::common::{CronSpec, RepositoryKind, RepositoryRef};
use kopiur_api::snapshot::Origin;
use kopiur_api::snapshot_replication::{IdentityMatcher, PolicyCopyMode, Pruning};
use kopiur_api::{SnapshotPolicy, SnapshotReplication, SnapshotReplicationPhase};
use kopiur_mover::workspec::{Operation, PolicyCopyModeSpec, PruningSpec};

use crate::consts::{
    SNAPSHOT_REPLICATION_COMPONENT, SNAPSHOT_REPLICATION_INSTANCE_LABEL,
    SNAPSHOT_REPLICATION_SLOT_ANNOTATION,
};
use crate::io::{self, ResolvedRepository};
use crate::jobs::{self};
use crate::replication_run::ReplicationCr;
use crate::snapshot_schedule::{jitter_defaults, tz_defaults};
use k8s_openapi::apimachinery::pkg::apis::meta::v1::OwnerReference;
use kopiur_api::backend::{Backend, FilesystemBackend, S3Backend};
use kopiur_api::common::{Encryption as Enc, RepositoryMode, SecretKeyRef};
use kopiur_api::snapshot_replication::{
    IdentitySelection, MigrateOptions, MirrorSourcePruning, NoPruning, SelectionSpec,
};
use kopiur_api::{SnapshotReplicationSpec, SnapshotReplicationStatus};
mod duplicate_reap;
mod identity_overlap;
mod label_values;
mod scheduling;
mod suspend_mid_run;
mod work_spec_and_creds;

fn srepl_with(cron: &str, status: Option<SnapshotReplicationStatus>) -> SnapshotReplication {
    let mut r = SnapshotReplication::new(
        "offsite",
        SnapshotReplicationSpec {
            source_ref: RepositoryRef {
                kind: RepositoryKind::Repository,
                name: "nas-primary".into(),
                namespace: None,
            },
            destination_ref: RepositoryRef {
                kind: RepositoryKind::ClusterRepository,
                name: "offsite-shared".into(),
                namespace: None,
            },
            schedule: CronSpec {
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
        },
    );
    r.metadata.uid = Some("uid-srepl-1".into());
    r.status = status;
    r
}

const REQ_RAW: &str = "2026-06-11T12:00:00Z";
