use super::*;

// --- backup_origin: status-first resolution (M4) ---------------------------
//
// `backup_origin` flipped from label-first to status-first to match the
// controller's `resolve_origin` (crates/controller/src/snapshot/plan.rs).
// These pin the status arm winning at UPDATE, the label surviving as the
// CREATE-time fallback, and — the actual hardening — a label flip NOT
// overriding an existing `status.origin` (the "origin-flip attack").

#[tokio::test]
async fn adopted_status_update_with_delete_is_admitted() {
    let mut body = review_body(
        "Snapshot",
        "billing",
        "u",
        json!({ "deletionPolicy": "Delete" }),
    );
    body["request"]["operation"] = json!("UPDATE");
    body["request"]["object"]["status"] = json!({ "origin": "adopted" });
    let (_s, v) = post_review(body).await;
    assert_eq!(
        v["response"]["allowed"], true,
        "adopted rows may carry any deletionPolicy: {v:?}"
    );
}

#[tokio::test]
async fn discovered_status_update_with_delete_is_denied() {
    let mut body = review_body(
        "Snapshot",
        "billing",
        "u",
        json!({ "deletionPolicy": "Delete" }),
    );
    body["request"]["operation"] = json!("UPDATE");
    body["request"]["object"]["status"] = json!({ "origin": "discovered" });
    let (_s, v) = post_review(body).await;
    assert_eq!(v["response"]["allowed"], false);
    let msg = v["response"]["status"]["message"].as_str().unwrap();
    assert!(msg.contains("Retain"), "msg was: {msg}");
}

#[tokio::test]
async fn label_flip_to_adopted_does_not_override_discovered_status() {
    // The origin-flip attack this hardening closes: a user cannot unlock
    // `deletionPolicy: Delete` on a catalog-discovered row by editing the
    // metadata LABEL — only the controller-owned `status.origin` (which still
    // says `discovered`) governs. Label-first would have admitted this.
    let mut body = review_body(
        "Snapshot",
        "billing",
        "u",
        json!({ "deletionPolicy": "Delete" }),
    );
    body["request"]["operation"] = json!("UPDATE");
    body["request"]["object"]["status"] = json!({ "origin": "discovered" });
    body["request"]["object"]["metadata"]["labels"] =
        json!({ "kopiur.home-operations.com/origin": "adopted" });
    let (_s, v) = post_review(body).await;
    assert_eq!(
        v["response"]["allowed"], false,
        "status-first must win over a flipped label: {v:?}"
    );
    let msg = v["response"]["status"]["message"].as_str().unwrap();
    assert!(msg.contains("Retain"), "msg was: {msg}");
}

#[tokio::test]
async fn create_with_only_the_discovered_label_still_resolves_discovered() {
    // No `status` at all on CREATE (a brand-new object never has one yet) — the
    // label fallback must still resolve `discovered` and default `Retain`,
    // byte-identical to pre-M4 behavior.
    let mut body = review_body("Snapshot", "billing", "u", json!({}));
    body["request"]["object"]["metadata"]["labels"] =
        json!({ "kopiur.home-operations.com/origin": "discovered" });
    let (_s, v) = post_review(body).await;
    assert_eq!(v["response"]["allowed"], true);
    let patch = decode_patch(&v);
    let has_retain = patch
        .iter()
        .any(|op| op["path"] == "/spec/deletionPolicy" && op["value"] == "Retain");
    assert!(
        has_retain,
        "expected Retain default via the label fallback: {patch:?}"
    );
}

#[tokio::test]
async fn unrecognized_origin_marker_is_admitted_inert_with_a_warning() {
    // An origin label this build cannot parse (typo / forged / written by a
    // NEWER operator during version skew) must be ADMITTED — refusing would
    // wedge finalizer removal on such rows — but with a loud warning and
    // NONE of the Manual-origin surface: no `Delete` deletionPolicy
    // default, no config label stamp (a policyRef is present to prove the
    // stamp is withheld deliberately).
    let mut body = review_body(
        "Snapshot",
        "billing",
        "u",
        json!({ "policyRef": { "name": "nightly" } }),
    );
    body["request"]["object"]["metadata"]["labels"] =
        json!({ "kopiur.home-operations.com/origin": "frobnicated" });
    let (_s, v) = post_review(body).await;
    assert_eq!(v["response"]["allowed"], true, "{v:?}");
    let warnings = v["response"]["warnings"]
        .as_array()
        .expect("a warning must surface the unclassifiable origin");
    assert!(
        warnings
            .iter()
            .any(|w| w.as_str().unwrap_or_default().contains("origin")),
        "{warnings:?}"
    );
    let patch = decode_patch(&v);
    assert!(
        !patch.iter().any(|op| op["path"] == "/spec/deletionPolicy"),
        "no deletionPolicy default for an unclassifiable origin: {patch:?}"
    );
    assert!(
        !patch
            .iter()
            .any(|op| op["path"].as_str().unwrap_or_default().contains("config")),
        "no config label stamp for an unclassifiable origin: {patch:?}"
    );
}

#[tokio::test]
async fn replicated_labeled_create_defaults_delete_but_never_the_config_label() {
    // A (hand-made) `origin: replicated` row gets the produced-row Delete
    // default — the controller manages the dest-side manifest lifecycle —
    // but must NEVER earn the policy config label, even with a policyRef:
    // GFS retention must never select replicated rows.
    let mut body = review_body(
        "Snapshot",
        "billing",
        "u",
        json!({ "policyRef": { "name": "nightly" } }),
    );
    body["request"]["object"]["metadata"]["labels"] =
        json!({ "kopiur.home-operations.com/origin": "replicated" });
    let (_s, v) = post_review(body).await;
    assert_eq!(v["response"]["allowed"], true, "{v:?}");
    let patch = decode_patch(&v);
    assert!(
        patch
            .iter()
            .any(|op| op["path"] == "/spec/deletionPolicy" && op["value"] == "Delete"),
        "expected the produced-row Delete default: {patch:?}"
    );
    assert!(
        !patch
            .iter()
            .any(|op| op["path"].as_str().unwrap_or_default().contains("config")),
        "replicated rows must never earn the config label: {patch:?}"
    );
}
