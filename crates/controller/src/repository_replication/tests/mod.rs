use super::*;
use crate::snapshot_schedule::{jitter_defaults, tz_defaults};
use kopiur_api::backend::{Backend, FilesystemBackend, S3Backend};
use kopiur_api::common::{
    CronSpec, Encryption, RepositoryKind, RepositoryMode, RepositoryRef, SecretKeyRef,
};
use kopiur_api::{RepositoryReplicationSpec, RepositoryReplicationStatus};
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
            destination: Backend::S3(S3Backend {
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
