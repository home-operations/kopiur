use super::*;
use k8s_openapi::api::batch::v1::{JobCondition, JobStatus};
use kube::api::ObjectMeta;
mod generic_cr;
mod request_parsing;
mod run_phase;
mod suspension_heal;

fn annotated(pairs: &[(&str, &str)]) -> BTreeMap<String, String> {
    pairs
        .iter()
        .map(|(k, v)| ((*k).to_string(), (*v).to_string()))
        .collect()
}

fn requested(raw: &str) -> BTreeMap<String, String> {
    annotated(&[(RUN_REQUESTED_ANNOTATION, raw)])
}

fn status(raw: &str, phase: ReplicationManualRunPhase) -> ReplicationManualRunStatus {
    ReplicationManualRunStatus {
        requested_at: Some(raw.to_string()),
        phase: Some(phase),
        completed_at: None,
    }
}

fn job(annotations: Option<BTreeMap<String, String>>, condition: Option<(&str, &str)>) -> Job {
    Job {
        metadata: ObjectMeta {
            name: Some("j".into()),
            annotations,
            ..Default::default()
        },
        status: condition.map(|(type_, status)| JobStatus {
            conditions: Some(vec![JobCondition {
                type_: type_.into(),
                status: status.into(),
                ..Default::default()
            }]),
            ..Default::default()
        }),
        ..Default::default()
    }
}

const RAW: &str = "2026-06-11T12:00:00Z";
