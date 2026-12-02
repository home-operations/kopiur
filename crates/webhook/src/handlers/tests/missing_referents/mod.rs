use super::*;

mod fork_guard;
mod maintenance_owner;
mod referent_lookups;

/// A `Client` that answers EVERY request with `status` + a Kubernetes
/// `Status` body, the way the API server answers a GET of an absent
/// object (404) or an RBAC/apiserver fault (403/500).
fn status_client(status: u16, reason: &'static str) -> Client {
    kopiur_testkit::status_client(status, reason, "test-ns")
}

fn not_found_client() -> Client {
    status_client(404, "NotFound")
}

/// Assert `req` is admitted with a missing-referent warning naming `field`.
async fn assert_admitted_with_missing_warning(req: AdmissionRequest<DynamicObject>, field: &str) {
    let client = not_found_client();
    let resp = dispatch(&req, Some(&client)).await;
    assert!(
        resp.allowed,
        "a reference to a not-yet-existing object must be ADMITTED (#677), got: {}",
        resp.result.message
    );
    let warnings = resp.warnings.unwrap_or_default();
    assert!(
        warnings
            .iter()
            .any(|w| w.starts_with(&format!("{field}: ")) && w.contains("does not exist yet")),
        "expected a missing-referent warning for {field}, got {warnings:?}"
    );
}

fn replication_spec(source_kind: &str) -> Value {
    json!({
        "sourceRef": { "kind": source_kind, "name": "onsite" },
        "destination": { "s3": { "bucket": "offsite", "endpoint": "https://s3.example" } },
        "schedule": { "cron": "0 4 * * *" },
    })
}
