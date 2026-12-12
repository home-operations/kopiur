use super::*;

use chrono::{DateTime, Utc};
use k8s_openapi::api::batch::v1::Job;
use kube::Api;

use kopiur_api::Maintenance;
use kopiur_kopia::MaintenanceMode;

use crate::snapshot_schedule::SLOT_REQUEUE_CAP as REQUEUE_CAP;

use crate::snapshot_schedule::{jitter_defaults, tz_defaults};

use kopiur_api::common::{CronSpec, RepositoryKind, RepositoryRef};

use kopiur_api::maintenance::RunStatus;

use kopiur_api::{MaintenanceSpec, MaintenanceStatus, Ownership, TakeoverPolicy};

fn maint_with(quick_cron: &str, full_cron: &str, status: Option<MaintenanceStatus>) -> Maintenance {
    let mut m = Maintenance::new(
        "nas-primary",
        MaintenanceSpec {
            repository: RepositoryRef {
                kind: RepositoryKind::Repository,
                name: "nas-primary".into(),
                namespace: None,
            },
            schedule: kopiur_api::MaintenanceSchedule {
                quick: CronSpec {
                    cron: quick_cron.into(),
                    jitter: None,
                    timezone: None,
                },
                full: CronSpec {
                    cron: full_cron.into(),
                    jitter: None,
                    timezone: None,
                },
                timezone: None,
            },
            ownership: Ownership {
                owner: "kopiur/prod/nas-primary".into(),
                owner_aliases: Vec::new(),
                takeover_policy: TakeoverPolicy::Never,
            },
            mover: None,
            failure_policy: None,
            credential_projection: None,
            readiness: None,
        },
    );
    m.metadata.uid = Some("uid-maint-1".into());
    m.status = status;
    m
}

fn run_at(ts: &str) -> RunStatus {
    RunStatus {
        last_run_at: Some(ts.into()),
        ..Default::default()
    }
}

fn handled_at(ts: &str) -> RunStatus {
    RunStatus {
        last_handled_at: Some(ts.into()),
        ..Default::default()
    }
}

mod due_slots;
mod manual_runs;
mod run_outcome;
mod schedule_defaults;
mod suspended_repository;
mod tenancy_gate;
