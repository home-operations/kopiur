//! A hand-written `Maintenance` naming a repository behind a kopia server.

use std::sync::Arc;

use http::StatusCode;
use serde_json::{Value, json};

use crate::consts::KOPIA_SERVER_REFUSED_REASON;
use crate::context::Context;
use crate::error::Error;
use crate::repository::tests::fixtures::{self, Log, lines};

#[tokio::test]
async fn a_server_repository_is_refused_on_the_status_and_runs_nothing() {
    for kind in ["Repository", "ClusterRepository"] {
        let cron = json!({ "cron": "* * * * *" });
        let object = json!({
            "apiVersion": "kopiur.home-operations.com/v1alpha1", "kind": "Maintenance",
            "metadata": { "name": "m", "namespace": "billing", "uid": "u", "generation": 2 },
            "spec": { "repository": { "kind": kind, "name": "nas" }, "ownership": { "owner": "o" },
                      "schedule": { "quick": cron, "full": cron } },
        });
        let repository = json!({
            "apiVersion": "kopiur.home-operations.com/v1alpha1", "kind": kind,
            "metadata": { "name": "nas", "namespace": "billing", "uid": "r" },
            "spec": { "allowedNamespaces": { "all": true }, "backend": { "kopiaServer": {
                "url": "https://kopia:51515",
                "login": { "username": "u", "hostname": "h",
                           "passwordSecretRef": { "name": "login" } },
            } } },
            "status": { "phase": "Ready" },
        });
        let maint = serde_json::from_value(object.clone()).unwrap();
        let log = Log::default();
        let client = fixtures::recording_client(log.clone(), move |_, path| {
            let body = if path.contains("repositories/") {
                repository.clone()
            } else {
                object.clone()
            };
            (StatusCode::OK, body)
        });
        let ctx = Arc::new(Context::test_context(client));
        let err = super::super::reconcile(Arc::new(maint), ctx)
            .await
            .unwrap_err();
        assert!(
            matches!(err, Error::ServerRepositoryRefused(_)),
            "{kind}: {err:?}"
        );

        assert!(
            lines(&log).iter().all(|l| !l.contains("/jobs")),
            "{:?}",
            lines(&log)
        );
        let log = log.lock().unwrap();
        let patch = log
            .iter()
            .find(|s| s.line.ends_with("/maintenances/m/status"));
        let conditions = &patch.expect("a status write").body["status"]["conditions"];
        let ready = conditions
            .as_array()
            .unwrap()
            .iter()
            .find(|c| c["type"] == "Ready")
            .unwrap();
        assert_eq!(ready["status"], Value::from("False"), "{kind}");
        assert_eq!(ready["reason"], KOPIA_SERVER_REFUSED_REASON, "{kind}");
        assert_eq!(ready["message"], err.to_string(), "{kind}");
    }
}
