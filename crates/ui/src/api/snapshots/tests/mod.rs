use super::*;
use std::sync::Arc;

use chrono::{DateTime, Utc};

use kopiur_api::common::RepositoryKind;
use kopiur_api::{Origin, Snapshot, SnapshotPhase, SnapshotPolicy};
use kopiur_ops::snapshots::{RepoFilter, policy_of};
use kopiur_ui_model::views::{RetentionCandidate, SnapshotRefView, SnapshotRow};

use crate::api::paginate;

use super::plan::{no_governing_policy, not_retention_governed, plan_too_large};
use super::query::{bad_origin, bad_phase, repository_namespace_required};

use kopiur_api::testutil::from_yaml;
use kopiur_ui_model::views::{OriginView, SnapshotPhaseView};

/// A snapshot, spelled with only the fields a test cares about.
fn snapshot(yaml: &str) -> Arc<Snapshot> {
    Arc::new(from_yaml(yaml))
}

/// A snapshot as the operator actually produces one: BOTH the config and
/// origin labels (the operator mirrors `status.origin` onto the label) plus
/// the status. The label pair is what the CLI's server-side selector filters
/// on, so a fixture carrying only the status would not exercise the filter
/// the two front ends now share.
fn nightly_run(name: &str, start: &str, phase: &str) -> Arc<Snapshot> {
    snapshot(&format!(
        r#"
apiVersion: kopiur.home-operations.com/v1alpha1
kind: Snapshot
metadata:
  name: {name}
  namespace: media
  labels:
    "kopiur.home-operations.com/config": nightly
    "kopiur.home-operations.com/origin": scheduled
spec:
  policyRef: {{ name: nightly }}
status:
  phase: {phase}
  origin: scheduled
  timing: {{ startTime: "{start}", endTime: "{start}" }}
  snapshot:
    kopiaSnapshotID: k-{name}
    identity: {{ username: kopiur, hostname: media, sourcePath: /data }}
  resolved:
    repository: {{ kind: Repository, name: nas, namespace: media }}
"#
    ))
}

mod filtering_and_paging;
mod retention_plan;
mod retention_preview;
mod row_projection;
