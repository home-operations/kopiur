use super::*;

use chrono::{DateTime, Utc};
use kube::ResourceExt;

use kopiur_api::common::CronSpec;
use kopiur_api::{RepositoryReplication, RepositoryReplicationPhase};
use kopiur_mover::workspec::Operation;

use crate::io::ResolvedRepository;
use crate::jobs::{self};
use crate::replication_run::ReplicationCr;
use crate::snapshot_schedule::{jitter_defaults, tz_defaults};
use kopiur_api::backend::{Backend, DirectBackend, FilesystemBackend, S3Backend};
use kopiur_api::common::{Encryption, RepositoryKind, RepositoryMode, RepositoryRef, SecretKeyRef};
use kopiur_api::{RepositoryReplicationSpec, RepositoryReplicationStatus};
mod label_values;
mod scheduling;
mod suspend_mid_run;
mod work_spec;

fn repl_with(cron: &str, status: Option<RepositoryReplicationStatus>) -> RepositoryReplication {
    let mut r = RepositoryReplication::new(
        "offsite",
        RepositoryReplicationSpec {
            source_ref: RepositoryRef {
                kind: RepositoryKind::Repository,
                name: "nas-primary".into(),
                namespace: None,
            },
            destination: DirectBackend::S3(S3Backend {
                bucket: "mirror".into(),
                prefix: None,
                endpoint: None,
                region: None,
                auth: None,
                tls: None,
            }),
            schedule: CronSpec {
                cron: cron.into(),
                jitter: None,
                timezone: None,
            },
            mover: None,
            suspend: false,
            sync: None,
        },
    );
    r.metadata.uid = Some("uid-repl-1".into());
    r.status = status;
    r
}
