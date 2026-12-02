use super::*;
use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;
use std::time::{Duration, Instant};

use futures::future::BoxFuture;

use kopiur_ops::OpsError;

use crate::auth::identity::Identity;
use crate::metrics::UiMetrics;

use super::decisions::{Clock, Decisions, Reviewer};
use super::review::decision;
use std::sync::atomic::{AtomicU64, Ordering};

use k8s_openapi::api::authorization::v1::SubjectAccessReviewStatus;
use kopiur_api::{ClusterRepository, Snapshot};
use kopiur_ui_model::identity::IdentitySource;
use kube::api::ObjectMeta;

/// A clock the test drives by hand. `Instant` cannot be constructed from a
/// timestamp, so it is anchored at one `Instant::now()` and advanced by an
/// offset the test controls.
struct FakeClock {
    base: Instant,
    offset_millis: Arc<AtomicU64>,
}

/// A [`Clock`] plus the millisecond offset handle that advances it.
fn fake_clock() -> (Clock, Arc<AtomicU64>) {
    let offset_millis = Arc::new(AtomicU64::new(0));
    let clock = FakeClock {
        base: Instant::now(),
        offset_millis: Arc::clone(&offset_millis),
    };
    let f: Clock = Arc::new(move || {
        clock.base + Duration::from_millis(clock.offset_millis.load(Ordering::SeqCst))
    });
    (f, offset_millis)
}

fn identity(user: &str, groups: &[&str]) -> Identity {
    Identity {
        user: user.to_owned(),
        groups: groups.iter().map(|g| (*g).to_owned()).collect(),
        dropped_groups: Vec::new(),
        email: None,
        extra: BTreeMap::new(),
        source: IdentitySource::TrustedHeaders,
    }
}

/// A `Snapshot` that exists only to carry a `metadata.namespace`. Every
/// `SnapshotSpec` field is optional, so an empty spec is a valid one.
fn snapshot_in(namespace: Option<&str>) -> Arc<Snapshot> {
    let mut s = Snapshot::new(
        "nightly",
        serde_json::from_value(serde_json::json!({})).expect("SnapshotSpec is all-optional"),
    );
    s.metadata = ObjectMeta {
        name: Some("nightly".to_owned()),
        namespace: namespace.map(str::to_owned),
        ..Default::default()
    };
    Arc::new(s)
}

/// The minimum `ClusterRepositorySpec` the CRD accepts. Parsed the way the
/// cluster parses it (YAML -> JSON value -> typed) per the repo convention.
fn cluster_repository() -> Arc<ClusterRepository> {
    let spec = kopiur_api::testutil::from_yaml(
        r#"
backend: { filesystem: { path: /repo } }
encryption: { passwordSecretRef: { name: s, namespace: kopiur-system } }
allowedNamespaces: { all: true }
"#,
    );
    Arc::new(ClusterRepository::new("central", spec))
}

mod filter_visible;
mod review_flow;
mod sar_key;
mod ttl_and_bounds;
