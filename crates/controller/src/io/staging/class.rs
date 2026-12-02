//! `VolumeSnapshotClass` selection: the pure class decision and the cluster
//! listing it decides over.

use super::{DEFAULT_CLASS_ANNOTATION, list_csi_classes, volume_snapshot_class_ar};
use crate::error::Result;

/// A `VolumeSnapshotClass` as far as class selection cares.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ClassInfo {
    /// `metadata.name`.
    pub name: String,
    /// `.driver` (the CSI driver the class snapshots).
    pub driver: String,
    /// Whether it carries the default-class annotation.
    pub is_default: bool,
}

/// The pure outcome of picking a `VolumeSnapshotClass` for a source provisioner.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ClassDecision {
    /// Set this class name explicitly on the VolumeSnapshot.
    Use(String),
    /// An explicit `volumeSnapshotClassName` was given but no such class exists.
    ExplicitNotFound(String),
    /// No class's driver matches the source provisioner.
    NoneForDriver(String),
    /// Several classes match the driver and none (or more than one) is the default —
    /// the user must name one explicitly.
    Ambiguous {
        /// The source provisioner the candidates matched.
        driver: String,
        /// The candidate class names.
        candidates: Vec<String>,
    },
}

/// Pick the `VolumeSnapshotClass` for a source `provisioner`. **Pure** over the listed
/// classes (the cluster read is the caller's). Precedence: an explicit name wins (if it
/// exists); otherwise the single class whose driver matches; otherwise — among several
/// matches — the unique default-annotated one; otherwise `Ambiguous`/`NoneForDriver`.
///
/// An absent, empty, or whitespace-only `explicit` all mean the same thing: **unset** —
/// fall through to auto-selection. `Option<&str>` alone is a leaky representation here,
/// because `Some("")` is not a nameable Kubernetes object, and GitOps templating produces
/// it routinely: a Flux/Kustomize `volumeSnapshotClassName: ${KOPIUR_SNAPSHOTCLASS}`
/// post-build substitution renders empty whenever the variable is undefined. Normalizing
/// here rather than at the call site makes the invalid state unreachable for every caller,
/// and keeps the behavior provable in unit tests (the one production call site is async and
/// `kube::Client`-bound, so only the e2e tier reaches it).
pub fn decide_class(
    classes: &[ClassInfo],
    provisioner: &str,
    explicit: Option<&str>,
) -> ClassDecision {
    let explicit = explicit.map(str::trim).filter(|s| !s.is_empty());
    if let Some(name) = explicit {
        return if classes.iter().any(|c| c.name == name) {
            ClassDecision::Use(name.to_string())
        } else {
            ClassDecision::ExplicitNotFound(name.to_string())
        };
    }
    let candidates: Vec<&ClassInfo> = classes.iter().filter(|c| c.driver == provisioner).collect();
    match candidates.as_slice() {
        [] => ClassDecision::NoneForDriver(provisioner.to_string()),
        [only] => ClassDecision::Use(only.name.clone()),
        many => {
            let defaults: Vec<&&ClassInfo> = many.iter().filter(|c| c.is_default).collect();
            if let [the_default] = defaults.as_slice() {
                ClassDecision::Use(the_default.name.clone())
            } else {
                ClassDecision::Ambiguous {
                    driver: provisioner.to_string(),
                    candidates: many.iter().map(|c| c.name.clone()).collect(),
                }
            }
        }
    }
}

/// List the cluster's `VolumeSnapshotClass`es, or `None` when the snapshot CRDs are not
/// installed (the API group is absent → the list 404s / "could not find the requested
/// resource"). Distinguishing absence from a transient error lets the caller emit the
/// precise `SnapshotStackMissing` guidance.
pub async fn list_snapshot_classes(client: &kube::Client) -> Result<Option<Vec<ClassInfo>>> {
    list_csi_classes(
        client,
        &volume_snapshot_class_ar(),
        DEFAULT_CLASS_ANNOTATION,
    )
    .await
}
