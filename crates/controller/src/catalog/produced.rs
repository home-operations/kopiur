//! "Produced snapshots are not discovered": the repository CR a scan runs for,
//! and the kopia ids its own scheduled/manual `Snapshot` CRs already carry.

use std::collections::BTreeSet;

use kube::ResourceExt;

use kopiur_api::common::RepositoryKind;
use kopiur_api::snapshot::repository_ref_for;
use kopiur_api::{Origin, Snapshot};

use crate::consts::{REPOSITORY_UID_LABEL, SNAPSHOT_ID_LABEL};

/// The repository CR a scan runs for, for matching produced `Snapshot` CRs.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ScanOwner<'a> {
    /// A namespaced `Repository`.
    Repository {
        /// CR name.
        name: &'a str,
        /// CR namespace.
        namespace: &'a str,
    },
    /// A cluster-scoped `ClusterRepository`.
    ClusterRepository {
        /// CR name.
        name: &'a str,
    },
}

impl ScanOwner<'_> {
    fn kind(&self) -> RepositoryKind {
        match self {
            ScanOwner::Repository { .. } => RepositoryKind::Repository,
            ScanOwner::ClusterRepository { .. } => RepositoryKind::ClusterRepository,
        }
    }
}

/// The kopia snapshot ids of scheduled/manual/adopted/replicated `Snapshot`
/// CRs that resolve to this repository CR. These are this cluster's *produced*
/// (or adopted-into-managed, or replication-copied) snapshots: a rescan must
/// never duplicate them as discovered rows. Origin uses
/// [`crate::snapshot::resolve_origin`]'s precedence (status, then label,
/// default manual; unparseable ⇒ conservative suppression) — NOT the label
/// alone, because a bare `kubectl create` manual Snapshot may never carry the
/// origin label. Pure.
///
/// A row contributes its id through either of two arms:
/// - **status arm**: `status.resolved.repository` (or the owner reference — the
///   same derivation `Restore` and the kubectl plugin use) matches `owner`, and
///   `status.snapshot.kopiaSnapshotID` is set;
/// - **label arm**: the controller-stamped `REPOSITORY_UID_LABEL` equals this
///   repository's live `repo_uid` and `SNAPSHOT_ID_LABEL` is present. Adopted
///   rows carry both labels from CREATION (`adoption::build_adopted_snapshot`)
///   but resolve no repository ref until their status patch lands — without
///   this arm, a scan in that window re-materializes a just-adopted id as a
///   discovered row, which the next adoption pass deletes again (churn).
///
/// Trust model: labels are user-forgeable, but this arm can only SUPPRESS a
/// discovered row for the forged id — it never deletes anything and never
/// grants GFS participation (`snapshot_policy::retention_view` still requires
/// controller-written `status.snapshot` provenance). The status arm remains the
/// primary classifier once status lands.
pub fn produced_ids_for(
    owner: ScanOwner<'_>,
    repo_uid: &str,
    snapshots: &[Snapshot],
) -> BTreeSet<String> {
    snapshots
        .iter()
        .filter(|s| match crate::snapshot::resolve_origin(s) {
            // Adopted ids must never re-materialize as discovered rows either;
            // nor replicated copies — the copy CR *is* the row for its
            // dest-side manifest, so its id counting as "produced" is the
            // suppression that stops a rescan minting a duplicate discovered
            // twin for every copy.
            Some(Origin::Scheduled | Origin::Manual | Origin::Adopted | Origin::Replicated) => true,
            Some(Origin::Discovered) => false,
            // Unparseable origin marker: conservative SUPPRESSION. Counting the
            // id as produced can only prevent a duplicate discovered row from
            // being minted — it never deletes anything and never grants GFS
            // participation — while NOT counting it would re-materialize a row
            // this build cannot classify as a second, competing CR.
            None => true,
        })
        .filter_map(|s| {
            let status_arm = || {
                let rref = repository_ref_for(s)?;
                if rref.kind != owner.kind() {
                    return None;
                }
                let matches = match owner {
                    ScanOwner::Repository { name, namespace } => {
                        let ref_ns = rref
                            .namespace
                            .clone()
                            .or_else(|| s.namespace())
                            .unwrap_or_default();
                        rref.name == name && ref_ns == namespace
                    }
                    ScanOwner::ClusterRepository { name } => rref.name == name,
                };
                if !matches {
                    return None;
                }
                s.status
                    .as_ref()
                    .and_then(|st| st.snapshot.as_ref())
                    .map(|i| i.kopia_snapshot_id.clone())
            };
            let label_arm = || {
                let labels = s.labels();
                if labels.get(REPOSITORY_UID_LABEL).map(String::as_str) != Some(repo_uid) {
                    return None;
                }
                labels
                    .get(SNAPSHOT_ID_LABEL)
                    .filter(|id| !id.is_empty())
                    .cloned()
            };
            status_arm().or_else(label_arm)
        })
        .collect()
}
