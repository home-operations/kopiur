//! Leaked shared `VolumeGroupSnapshot`s (#346): the min-age floor, the
//! kernel, and the deletes.

use std::collections::HashSet;

use kube::api::DeleteParams;
use kube::core::DynamicObject;
use kube::{Api, ResourceExt};

/// Never sweep a shared `VolumeGroupSnapshot` younger than this, no matter how
/// aggressive the configured sweep interval.
///
/// The group is applied by whichever member reaches staging first, and its
/// siblings may not exist yet — so for a window there is a real group that no
/// live `Snapshot` references. Without this floor a sweep landing in that
/// window would delete a capture N backups are about to restore from.
pub const GROUP_MIN_AGE_FLOOR_SECS: i64 = 15 * 60;

/// **Pure.** The leaked shared `VolumeGroupSnapshot`s: kopiur-managed, older
/// than the min-age floor, and named by NO live `Snapshot`'s
/// `spec.source.group`.
///
/// The min-age floor is what makes this safe against the create race: a group
/// is applied by whichever member reaches staging first, and its siblings may
/// not have been created yet. Without the floor a sweep landing in that window
/// would delete a capture that is about to be needed.
pub fn group_snapshot_candidates<'a>(
    groups: &'a [DynamicObject],
    live_groups: &HashSet<(String, String)>,
    min_age_secs: i64,
    now_unix: i64,
) -> Vec<&'a DynamicObject> {
    let floor = min_age_secs.max(GROUP_MIN_AGE_FLOOR_SECS);
    groups
        .iter()
        .filter(|g| {
            let key = (g.namespace().unwrap_or_default(), g.name_any());
            if live_groups.contains(&key) {
                return false;
            }
            g.metadata
                .creation_timestamp
                .as_ref()
                .map(|t| now_unix - t.0.as_second() >= floor)
                // No creationTimestamp: a partially-read object. Leave it —
                // this backstop must never be the thing that loses a capture.
                .unwrap_or(false)
        })
        .collect()
}

/// Delete the leaked shared groups (background propagation, so their member
/// VolumeSnapshots go too), tolerating a 404.
pub(super) async fn delete_group_snapshot_victims(
    client: &kube::Client,
    victims: Vec<&DynamicObject>,
) -> usize {
    let mut deleted = 0;
    for g in victims {
        let ns = g.namespace().unwrap_or_default();
        let name = g.name_any();
        let api: Api<DynamicObject> = Api::namespaced_with(
            client.clone(),
            &ns,
            &crate::io::group_staging::volume_group_snapshot_ar(),
        );
        match api.delete(&name, &DeleteParams::background()).await {
            Ok(_) => {
                tracing::info!(namespace = %ns, name = %name, "swept leaked VolumeGroupSnapshot (no live Snapshot references it)");
                deleted += 1;
            }
            Err(kube::Error::Api(e)) if e.code == 404 => {}
            Err(e) => {
                tracing::warn!(namespace = %ns, name = %name, error = %e, "could not sweep leaked VolumeGroupSnapshot");
            }
        }
    }
    deleted
}
