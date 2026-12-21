//! Snapshot-population enumeration (#382 M3): reflector-store-backed reads of
//! a namespace's `Snapshot` children with the cold-cache live-LIST fallback,
//! and the live re-verification a store-derived selection needs before acting.

use kube::api::ListParams;
use kube::{Api, ResourceExt};

use kopiur_api::Snapshot;

use crate::context::Context;
use crate::error::Result;

/// **Pure** (#382 M3, audit C4). Whether a cached `Snapshot` row belongs to
/// the namespaced label population `namespace` + `label_key=label_value`.
///
/// The namespace check is NOT optional: the Snapshot reflector store is
/// install-scope-wide, so a label-only filter would merge another namespace's
/// same-named policy/schedule children into this owner's population — for the
/// retention path that means cross-namespace GFS math and cross-namespace
/// deletion. Every in-process filter that replaces a namespaced label-selector
/// LIST must go through this predicate (or reproduce both checks).
pub fn snapshot_matches(s: &Snapshot, namespace: &str, label_key: &str, label_value: &str) -> bool {
    s.namespace().as_deref() == Some(namespace)
        && s.labels().get(label_key).map(String::as_str) == Some(label_value)
}

/// The CR a label-selected `Snapshot` population belongs to.
///
/// A name label is [`kopiur_api::naming::label_value`]: the name itself up to
/// 63 characters, a hash past that. That mapping is NOT injective: a CR named
/// exactly `<46-char head>-<16 hex>` carries, unhashed, the very value a
/// longer name hashes to. A population selected by the label alone can
/// therefore hold another CR's children, and the paths that read it DELETE
/// (retention, the policy and schedule cascades, the failed-history prune). So
/// every row is also checked against what it says about its own owner
/// ([`ChildOwner::owns`]).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum ChildOwner<'a> {
    /// The children of a `SnapshotPolicy`, by [`crate::consts::CONFIG_LABEL`].
    Policy(&'a str),
    /// The children of a `SnapshotSchedule`, by [`crate::consts::SCHEDULE_LABEL`].
    Schedule(&'a str),
}

impl<'a> ChildOwner<'a> {
    /// The label the population is selected by.
    pub(crate) fn label_key(self) -> &'static str {
        match self {
            Self::Policy(_) => crate::consts::CONFIG_LABEL,
            Self::Schedule(_) => crate::consts::SCHEDULE_LABEL,
        }
    }

    /// The owner's full name.
    pub(crate) fn name(self) -> &'a str {
        match self {
            Self::Policy(name) | Self::Schedule(name) => name,
        }
    }

    /// The owner name `child` itself records, apart from the label: its
    /// `spec.policyRef.name`, or the name of its `SnapshotSchedule` owner
    /// reference. `None` for a row that records none (hand-labelled, or from
    /// an operator that did not write one).
    fn claimed_by(self, child: &Snapshot) -> Option<&str> {
        match self {
            Self::Policy(_) => child.spec.policy_ref.as_ref().map(|r| r.name.as_str()),
            Self::Schedule(_) => child
                .metadata
                .owner_references
                .as_deref()
                .unwrap_or_default()
                .iter()
                .find(|r| r.kind == "SnapshotSchedule")
                .map(|r| r.name.as_str()),
        }
    }

    /// **Pure.** Whether a row that matched this owner's label is really its
    /// child:
    ///
    /// - the row records an owner name: it must be this owner's;
    /// - it records none: the label is all there is, and it is trusted only
    ///   when it is this owner's name VERBATIM (the name fits a label
    ///   unhashed). A hashed label on a row that names no owner could be
    ///   anyone's, and is left alone.
    pub(crate) fn owns(self, child: &Snapshot) -> bool {
        match self.claimed_by(child) {
            Some(claimed) => claimed == self.name(),
            None => kopiur_api::naming::label_value(self.name()) == self.name(),
        }
    }
}

/// Enumerate the `Snapshot` children of `owner` in `namespace` — those
/// carrying its label AND recording it as their owner ([`ChildOwner::owns`]) —
/// served from the Snapshot reflector store when it is published AND synced,
/// else via today's live label-selector LIST (#382 M3 — this replaces the
/// per-reconcile full-collection LISTs that were the headline apiserver load).
///
/// - **R2**: an unset or not-yet-synced store is NEVER read as "no children"
///   — that would erase a policy's whole population from retention math (and
///   let a schedule's Forbid gate see "no active runs") on a cold cache. The
///   fallback is a live LIST, never a deferral.
/// - **C4**: the store path filters namespace AND label ([`snapshot_matches`]).
/// - **C8**: the store's `Arc` rows are filtered first; only matches are
///   deep-cloned.
///
/// Consumers that select rows for DESTRUCTION from this population must
/// live-verify each selected row first ([`confirm_row_live`], audit C2).
///
/// **#887**: takes the owner's NAME and applies
/// [`kopiur_api::naming::label_value`] itself — the one bounding every writer
/// uses — so no caller can compare a raw over-long name against a hashed label
/// (which would read a policy's whole population as empty).
pub(crate) async fn snapshot_children(
    ctx: &Context,
    namespace: &str,
    owner: ChildOwner<'_>,
) -> Result<Vec<Snapshot>> {
    let label_key = owner.label_key();
    let label_value = kopiur_api::naming::label_value(owner.name());
    let label_value = label_value.as_str();
    if let Some(store) = ctx.synced_snapshot_store() {
        return Ok(store
            .state()
            .iter()
            .filter(|row| snapshot_matches(row.as_ref(), namespace, label_key, label_value))
            .filter(|row| owner.owns(row.as_ref()))
            .map(|row| (**row).clone())
            .collect());
    }
    let api: Api<Snapshot> = Api::namespaced(ctx.client.clone(), namespace);
    let lp = ListParams::default().labels(&format!("{label_key}={label_value}"));
    let mut rows = api.list(&lp).await?.items;
    rows.retain(|row| owner.owns(row));
    Ok(rows)
}

/// Every `Snapshot` in `namespace`, whatever its labels: the reflector store
/// when published AND synced (namespace-filtered, C4), else a live LIST of the
/// namespace. Same cold-cache rule as [`snapshot_children`] (R2): an unsynced
/// store is never read as "no Snapshots" — a schedule's concurrency gate reads
/// this to find runs it did not start (#584), and an empty answer would let it
/// fire beside them.
pub(crate) async fn namespace_snapshots(ctx: &Context, namespace: &str) -> Result<Vec<Snapshot>> {
    if let Some(store) = ctx.synced_snapshot_store() {
        return Ok(store
            .state()
            .iter()
            .filter(|row| row.namespace().as_deref() == Some(namespace))
            .map(|row| (**row).clone())
            .collect());
    }
    let api: Api<Snapshot> = Api::namespaced(ctx.client.clone(), namespace);
    Ok(api.list(&ListParams::default()).await?.items)
}

/// **Pure** (#382 M3, audits C2/C6): the trust-cache-for-selection /
/// verify-live-before-acting skip decision. A row selected from the reflector
/// store is actionable only if the LIVE read still finds it and it is not
/// already terminating:
///
/// - gone (`None`): a prune would 404-race a finished drain, and an adoption
///   CREATE would mint a phantom restore point for a snapshot whose CR
///   vanished (C6);
/// - terminating: its finalizer is already draining — re-deleting is noise,
///   and re-creating (adoption) would resurrect an id that is mid-expiry.
pub fn live_row_actionable(live: Option<&Snapshot>) -> bool {
    match live {
        Some(row) => row.metadata.deletion_timestamp.is_none(),
        None => false,
    }
}

/// Live-verify a store-derived selection before destruction or creation (#382
/// M3, audits C2/C6): one `get_opt` per SELECTED row (never per population
/// row), then the pure [`live_row_actionable`] decision. `Ok(false)` means
/// "skip this row" and has already been debug-logged.
pub(crate) async fn confirm_row_live(api: &Api<Snapshot>, name: &str) -> Result<bool> {
    let live = api.get_opt(name).await?;
    let actionable = live_row_actionable(live.as_ref());
    if !actionable {
        tracing::debug!(
            snapshot = %name,
            "skipping cache-selected row: gone or terminating on live read"
        );
    }
    Ok(actionable)
}
