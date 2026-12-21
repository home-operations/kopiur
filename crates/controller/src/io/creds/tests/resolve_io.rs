//! Hermetic IO test of `resolve_mover_creds`, one case per
//! [`CredsPlacement`]: what it reads, what it reaps, and in which order.
//!
//! In every case a stable projected copy from an EARLIER run (`…-creds-0`,
//! marked and owned by this CR) is sitting in the mover's namespace. It is a
//! plaintext copy of the repository's credentials, so each placement that
//! does not project must delete it before it does anything that can fail.

use super::*;

use std::sync::{Arc, Mutex};

use http::StatusCode;

use kopiur_api::creds::CredsSecretRef;

use crate::consts::{CREDS_SCOPE_CR, CREDS_SCOPE_LABEL};

const JOB_NS: &str = "apps";
const SOURCE_NS: &str = "kopiur-system";
const SECRET: &str = "repo-pw";

type Log = Arc<Mutex<Vec<String>>>;

fn prefix() -> CredsPrefix {
    CredsPrefix::snapshot_backup("snap")
}

fn copy_name() -> String {
    prefix().secret_name(0)
}

/// The earlier run's copy, as a metadata GET answers it.
fn stale_copy_meta() -> serde_json::Value {
    serde_json::json!({
        "apiVersion": "meta.k8s.io/v1", "kind": "PartialObjectMetadata",
        "metadata": {
            "name": copy_name(), "namespace": JOB_NS, "uid": "copy-uid", "resourceVersion": "4",
            "labels": { CREDS_SCOPE_LABEL: CREDS_SCOPE_CR },
            "ownerReferences": [owner("snap")],
        },
    })
}

/// The stale copy exists in [`JOB_NS`] (until deleted) and the source Secret
/// in [`SOURCE_NS`]; the user's own [`SECRET`] in [`JOB_NS`] does NOT. Applies
/// echo their body. Logs `METHOD path`.
fn apiserver(log: Log) -> kube::Client {
    kopiur_testkit::routed_client(JOB_NS, move |req| {
        log.lock()
            .expect("log")
            .push(format!("{} {}", req.method, req.path));
        let copy = format!("/api/v1/namespaces/{JOB_NS}/secrets/{}", copy_name());
        let source = format!("/api/v1/namespaces/{SOURCE_NS}/secrets/{SECRET}");
        match (req.method.as_str(), req.path.as_str()) {
            ("GET", path) if path == copy => (StatusCode::OK, stale_copy_meta()),
            ("GET", path) if path == source => (
                StatusCode::OK,
                serde_json::json!({
                    "apiVersion": "v1", "kind": "Secret",
                    "metadata": { "name": SECRET, "namespace": SOURCE_NS, "resourceVersion": "9" },
                    "data": { "KOPIA_PASSWORD": "cHc=" },
                }),
            ),
            ("DELETE", _) => (
                StatusCode::OK,
                serde_json::json!({ "kind": "Status", "apiVersion": "v1", "status": "Success" }),
            ),
            ("PATCH", _) => (StatusCode::OK, req.body.clone()),
            _ => (StatusCode::NOT_FOUND, kopiur_testkit::not_found_body()),
        }
    })
}

/// Resolve one ref to [`SECRET`] whose source namespace is `source`.
async fn resolve(
    source: Option<&str>,
    consumer_enabled: bool,
    owner_allowed: bool,
) -> (Result<MoverCreds>, Vec<String>) {
    let log: Log = Arc::default();
    let refs = [CredsSecretRef {
        name: SECRET.into(),
        namespace: source.map(str::to_string),
    }];
    let out = resolve_mover_creds(
        &apiserver(log.clone()),
        JOB_NS,
        &prefix(),
        &owner("snap"),
        &refs,
        consumer_enabled,
        owner_allowed,
        &ctx(),
    )
    .await;
    let calls = log.lock().expect("log").clone();
    (out, calls)
}

fn position(calls: &[String], call: &str) -> usize {
    calls
        .iter()
        .position(|c| c == call)
        .unwrap_or_else(|| panic!("`{call}` was never sent: {calls:#?}"))
}

fn delete_copy() -> String {
    format!("DELETE /api/v1/namespaces/{JOB_NS}/secrets/{}", copy_name())
}

fn get_own_secret() -> String {
    format!("GET /api/v1/namespaces/{JOB_NS}/secrets/{SECRET}")
}

fn reads_of_the_credential(calls: &[String]) -> Vec<&String> {
    calls
        .iter()
        .filter(|c| c.starts_with("GET") && c.ends_with(&format!("/secrets/{SECRET}")))
        .collect()
}

/// InPlace and SelfManaged: the stale copy is reaped BEFORE the presence
/// check, so it is gone even though the check then fails, and the error names
/// the namespace the mover Job runs in.
#[tokio::test]
async fn in_place_and_self_managed_reap_the_stale_copy_before_they_verify() {
    for (placement, source, consumer_enabled) in [
        ("InPlace", Some(JOB_NS), false),
        ("InPlace, consumer opted in", Some(JOB_NS), true),
        ("SelfManaged", Some(SOURCE_NS), false),
        ("SelfManaged, no source namespace", None, false),
    ] {
        let (out, calls) = resolve(source, consumer_enabled, true).await;
        let err = out.expect_err("the Secret is not in the mover's namespace");
        let Error::MissingDependency(msg) = &err else {
            panic!("{placement}: {err:?}");
        };
        assert!(
            msg.contains(&format!("does not exist in namespace `{JOB_NS}`")),
            "{placement}: names the job namespace: {msg}"
        );
        assert!(
            position(&calls, &delete_copy()) < position(&calls, &get_own_secret()),
            "{placement}: reap first, then verify: {calls:#?}"
        );
        assert!(
            !calls.iter().any(|c| c.contains(SOURCE_NS)),
            "{placement}: the source namespace is never read: {calls:#?}"
        );
    }
}

/// F5: the repository owner revoked projection (`Deny`), or the source
/// namespace can no longer be resolved. Both refuse — and both must first
/// delete the copy made while projection was allowed, or a revoked plaintext
/// credential stays in the tenant namespace for as long as the run errors.
/// Neither reads the credential anywhere.
#[tokio::test]
async fn a_denied_or_unresolved_projection_reaps_its_copy_and_reads_nothing() {
    for (placement, source, owner_allowed, expect) in [
        ("Deny", Some(SOURCE_NS), false, "credentialProjection"),
        ("UnresolvedSource", None, true, "namespace"),
    ] {
        let (out, calls) = resolve(source, true, owner_allowed).await;
        let err = out.expect_err("projection is refused");
        let Error::MissingDependency(msg) = &err else {
            panic!("{placement}: {err:?}");
        };
        assert!(msg.contains(expect), "{placement}: {msg}");
        assert!(
            calls.contains(&delete_copy()),
            "{placement}: the stale copy is reaped before the refusal: {calls:#?}"
        );
        assert!(
            reads_of_the_credential(&calls).is_empty(),
            "{placement}: no GET of the credential: {calls:#?}"
        );
        assert!(
            !calls.iter().any(|c| c.starts_with("PATCH")),
            "{placement}: nothing is written: {calls:#?}"
        );
    }
}

/// Project: the source is read from ITS namespace and the stable copy is
/// applied in the mover's; the copy is the name the mover loads, and it is
/// never deleted.
#[tokio::test]
async fn a_permitted_projection_applies_the_stable_copy() {
    let (out, calls) = resolve(Some(SOURCE_NS), true, true).await;
    let creds = out.expect("projection is permitted");
    assert_eq!(creds.names, [copy_name()]);
    assert_eq!(creds.projected, 1);
    let read_source = format!("GET /api/v1/namespaces/{SOURCE_NS}/secrets/{SECRET}");
    let apply_copy = format!("PATCH /api/v1/namespaces/{JOB_NS}/secrets/{}", copy_name());
    assert!(
        position(&calls, &read_source) < position(&calls, &apply_copy),
        "{calls:#?}"
    );
    assert!(!calls.contains(&delete_copy()), "{calls:#?}");
    assert!(
        !calls.contains(&get_own_secret()),
        "a projected ref does not look for a hand-placed Secret: {calls:#?}"
    );
}
