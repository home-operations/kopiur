//! The in-process bare-path arm does everything the namespaced arm did, for
//! BOTH kinds (arbiter verdict CTL-C-2).

use serde_json::{Value, json};

use kopiur_api::consts::INDEX_BLOB_HEALTH_CONDITION;

use super::owner::owner_stamp_plan;
use super::{ready_conditions, ready_patch};
use crate::context::Context;
use crate::repository::shared::RepoObject;
use crate::repository::tests::fixtures;

const NOW: &str = "2026-12-01T00:00:00+00:00";

fn ctx() -> Context {
    Context::test_context(kopiur_testkit::json_client(json!({}), "default"))
}

fn conditions_of(
    patch_conditions: &[k8s_openapi::apimachinery::pkg::apis::meta::v1::Condition],
) -> Vec<(String, String, String)> {
    patch_conditions
        .iter()
        .map(|c| (c.type_.clone(), c.status.clone(), c.reason.clone()))
        .collect()
}

/// For each kind: the healthy pass's status body carries `IndexBlobHealth`
/// plus `storageStats.indexBlobCount`, and the maintenance-owner plan yields
/// the kind's owner to stamp (the cluster arm used to skip both).
#[tokio::test]
async fn inprocess_filesystem_stamps_owner_and_index_health_for_both_kinds() {
    fn check<R: RepoObject>(repo: &R, name: &str, job_ns: &str, owner: &str, extra: Value) {
        let ready = ready_patch(repo, "U1", "rv-7", Some(12), NOW);
        assert!(
            ready
                .conditions
                .iter()
                .any(|c| c.type_ == INDEX_BLOB_HEALTH_CONDITION),
            "{}: IndexBlobHealth folded in: {:?}",
            R::KIND_STR,
            conditions_of(&ready.conditions)
        );
        assert_eq!(
            ready.status_patch["storageStats"]["indexBlobCount"],
            json!(12),
            "{}",
            R::KIND_STR
        );
        assert_eq!(
            ready.status_patch["phase"],
            json!("Ready"),
            "{}",
            R::KIND_STR
        );
        for (key, value) in extra.as_object().expect("object") {
            assert_eq!(&ready.status_patch[key], value, "{}: {key}", R::KIND_STR);
        }
        // An unreadable count leaves the prior count and condition alone.
        let blind = ready_patch(repo, "U1", "rv-7", None, NOW);
        assert!(
            blind.status_patch.get("storageStats").is_none(),
            "{}",
            R::KIND_STR
        );

        let (desired, _, _) = owner_stamp_plan(&ctx(), repo, name, job_ns);
        assert_eq!(desired.as_deref(), Some(owner), "{}", R::KIND_STR);
    }
    check(
        &fixtures::namespaced(json!({}), json!({})),
        "nas",
        "billing",
        "kopiur@kopiur-billing-nas",
        json!({}),
    );
    check(
        &fixtures::cluster(json!({}), json!({})),
        "shared",
        "kopia-system",
        "kopiur@kopiur-clusterrepository-shared",
        json!({ "allowedNamespaceCount": 2 }),
    );
    // The owner plan's gates hold for both kinds: ReadOnly never stamps.
    let ro = json!({ "mode": "ReadOnly" });
    assert_eq!(
        owner_stamp_plan(
            &ctx(),
            &fixtures::namespaced(ro.clone(), json!({})),
            "nas",
            "billing"
        )
        .0,
        None
    );
    assert_eq!(
        owner_stamp_plan(
            &ctx(),
            &fixtures::cluster(ro, json!({})),
            "shared",
            "kopia-system"
        )
        .0,
        None
    );
}

/// The conditions handed to the maintenance projection are this pass's — they
/// carry the fresh `Ready=True`/`Connected`, not the cached object's stale
/// `Ready=False`/`Suspended` (the cluster arm used to pass the cached ones,
/// which could erase the Ready/Connected entries it had just written).
#[test]
fn inprocess_maintenance_projection_uses_fresh_conditions() {
    let stale = json!({
        "conditions": [{
            "type": "Ready", "status": "False", "reason": "Suspended",
            "message": "suspended", "lastTransitionTime": "2026-01-01T00:00:00Z",
            "observedGeneration": 2
        }]
    });
    fn check<R: RepoObject>(repo: &R) {
        let ready = ready_patch(repo, "U1", "rv-7", Some(12), NOW);
        let projected = ready_conditions(&ready.conditions, Some(3));
        let ready_row = projected
            .iter()
            .find(|c| c.type_ == "Ready")
            .unwrap_or_else(|| panic!("{}: Ready present", R::KIND_STR));
        assert_eq!(
            (ready_row.status.as_str(), ready_row.reason.as_str()),
            ("True", "Connected"),
            "{}: the projection builds on this pass's Ready",
            R::KIND_STR
        );
        assert!(
            projected
                .iter()
                .any(|c| c.type_ == INDEX_BLOB_HEALTH_CONDITION),
            "{}: and keeps this pass's IndexBlobHealth",
            R::KIND_STR
        );
        // The cached object still says Suspended — what the cluster arm fed it.
        assert!(
            repo.conditions()
                .iter()
                .any(|c| c.type_ == "Ready" && c.reason == "Suspended")
        );
    }
    check(&fixtures::namespaced(json!({}), stale.clone()));
    check(&fixtures::cluster(json!({}), stale));
}
