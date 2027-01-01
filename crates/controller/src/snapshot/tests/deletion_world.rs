//! A deleted `Snapshot` reconciled against a small mock cluster: its repository, its
//! siblings, and whatever batch Jobs and results are there.

use std::sync::{Arc, Mutex};

use http::StatusCode;
use kube::runtime::controller::Action;
use serde_json::{Value, json};

use super::*;
use crate::repository::tests::fixtures::{self, Log};

/// The cluster. Everything lives in the namespace `billing`.
#[derive(Clone, Default)]
pub(super) struct World {
    /// `Repository billing/nas`.
    pub(super) repository: Value,
    /// Every `Snapshot`, in the API and in the operator's store.
    pub(super) snapshots: Vec<Value>,
    pub(super) jobs: Vec<Value>,
    pub(super) configmaps: Vec<Value>,
    /// The namespace is being deleted.
    pub(super) terminating: bool,
    /// Writes to paths that contain this fail.
    pub(super) broken: Option<&'static str>,
}

/// `Repository billing/nas` with `spec`, `Ready` and set up against `unique_id`.
pub(super) fn repository(spec: Value, unique_id: &str) -> Value {
    json!({ "apiVersion": "kopiur.home-operations.com/v1alpha1", "kind": "Repository",
            "metadata": { "name": "nas", "namespace": "billing", "uid": "uid-nas" },
            "spec": spec, "status": { "phase": "Ready", "uniqueId": unique_id } })
}

/// A finished backup of `path` that somebody deleted half a year ago.
pub(super) fn deleted(name: &str, path: &str) -> Value {
    json!({ "apiVersion": "kopiur.home-operations.com/v1alpha1", "kind": "Snapshot",
            "metadata": { "name": name, "namespace": "billing", "uid": format!("uid-{name}"),
                          "labels": {}, "generation": 1,
                          "deletionTimestamp": "2026-06-01T00:00:00Z",
                          "finalizers": [crate::consts::SNAPSHOT_CLEANUP_FINALIZER] },
            "spec": { "policyRef": { "name": "pg" }, "deletionPolicy": "Delete" },
            "status": { "phase": "Succeeded", "origin": "manual", "conditions": [],
                        "timing": { "startTime": "2026-05-01T00:00:00Z" },
                        "snapshot": { "kopiaSnapshotID": format!("k-{name}"), "identity": {
                            "username": "pg", "hostname": "billing", "sourcePath": path } },
                        "resolved": { "repository": { "kind": "Repository", "name": "nas",
                                                      "namespace": "billing" } } } })
}

/// A batch Job for `members` that finished at `at` with the condition `outcome`, or still
/// runs when that is empty.
pub(super) fn job(name: &str, members: &[&str], outcome: &str, at: &str) -> Value {
    let uids: Vec<String> = members.iter().map(|m| format!("uid-{m}")).collect();
    let status = match outcome {
        "" => json!({ "active": 1 }),
        _ => json!({ "conditions": [{ "type": outcome, "status": "True",
                                      "lastTransitionTime": at }] }),
    };
    let mut status = status;
    if outcome == "Complete" {
        status["completionTime"] = json!(at);
    }
    json!({ "apiVersion": "batch/v1", "kind": "Job",
            "metadata": { "name": name, "namespace": "billing", "annotations": {
                crate::consts::DELETE_MEMBERS_ANNOTATION: uids.join(",") } },
            "status": status })
}

/// Everything one reconcile did.
pub(super) struct Pass {
    pub(super) result: Result<Action>,
    /// `(request line, body)` of every write but Events.
    pub(super) writes: Vec<(String, Value)>,
}

impl World {
    /// Reconcile the Snapshot `name`.
    pub(super) async fn reconcile(&self, name: &str) -> Pass {
        let log: Log = Arc::new(Mutex::new(Vec::new()));
        let world = self.clone();
        let client =
            fixtures::recording_client(log.clone(), move |method, path| world.answer(method, path));
        let ctx = Context::test_context(client);
        let (store, mut writer) = kube::runtime::reflector::store::<Snapshot>();
        for snapshot in &self.snapshots {
            let snapshot = serde_json::from_value(snapshot.clone()).unwrap();
            writer.apply_watcher_event(&kube::runtime::watcher::Event::Apply(snapshot));
        }
        std::mem::forget(writer);
        ctx.snapshot_store.set(store).ok();
        let object = self.find(&self.snapshots, name).expect("the Snapshot");
        let backup = Arc::new(serde_json::from_value(object).unwrap());
        let result = reconcile(backup, Arc::new(ctx)).await;
        let writes = log
            .lock()
            .unwrap()
            .iter()
            .filter(|s| !s.line.starts_with("GET ") && !s.line.contains("/events"))
            .map(|s| (s.line.clone(), s.body.clone()))
            .collect();
        Pass { result, writes }
    }

    fn find(&self, objects: &[Value], name: &str) -> Option<Value> {
        let mut found = objects.iter().filter(|o| o["metadata"]["name"] == name);
        found.next().cloned()
    }

    fn answer(&self, method: &str, path: &str) -> (StatusCode, Value) {
        if method != "GET" && self.broken.is_some_and(|broken| path.contains(broken)) {
            let body = json!({ "kind": "Status", "apiVersion": "v1", "status": "Failure",
                               "reason": "Forbidden", "message": "no", "code": 403 });
            return (StatusCode::FORBIDDEN, body);
        }
        let path = path.trim_end_matches("/status");
        let name = path.rsplit('/').next().unwrap_or_default();
        let kinds: [(&str, &[Value]); 4] = [
            ("snapshots", &self.snapshots),
            ("jobs", &self.jobs),
            ("configmaps", &self.configmaps),
            ("repositories", std::slice::from_ref(&self.repository)),
        ];
        for (plural, objects) in kinds {
            if path.ends_with(&format!("/{plural}")) {
                return match method {
                    "GET" => (StatusCode::OK, json!({ "metadata": {}, "items": objects })),
                    _ => (
                        StatusCode::CREATED,
                        json!({ "metadata": { "name": "new" } }),
                    ),
                };
            }
            if path.ends_with(&format!("/{plural}/{name}")) {
                return match (self.find(objects, name), method) {
                    (Some(_), "DELETE") => (
                        StatusCode::OK,
                        json!({ "kind": "Status", "apiVersion": "v1", "status": "Success" }),
                    ),
                    (Some(object), _) => (StatusCode::OK, object),
                    (None, _) => fixtures::not_found(),
                };
            }
        }
        if path == "/api/v1/namespaces/billing" {
            let phase = if self.terminating {
                "Terminating"
            } else {
                "Active"
            };
            return (
                StatusCode::OK,
                json!({ "metadata": { "name": "billing" }, "status": { "phase": phase } }),
            );
        }
        if path.contains("/secrets/") && !path.contains("-creds-") {
            return (StatusCode::OK, json!({ "metadata": { "name": name } }));
        }
        if method == "GET" && path.ends_with("/secrets") {
            return (StatusCode::OK, json!({ "metadata": {}, "items": [] }));
        }
        match method {
            "GET" | "DELETE" => fixtures::not_found(),
            _ => (StatusCode::OK, json!({ "metadata": { "name": name } })),
        }
    }
}

impl Pass {
    /// The write whose request line contains `needle`, if there is exactly one.
    pub(super) fn write(&self, needle: &str) -> Option<&Value> {
        let mut found = self.writes.iter().filter(|(line, _)| line.contains(needle));
        match (found.next(), found.next()) {
            (Some((_, body)), None) => Some(body),
            (Some(_), Some(_)) => panic!("{needle}: {:?}", self.lines()),
            (None, _) => None,
        }
    }

    pub(super) fn lines(&self) -> Vec<&str> {
        self.writes.iter().map(|(line, _)| line.as_str()).collect()
    }

    /// Whether `name` lost its finalizer.
    pub(super) fn released(&self, name: &str) -> bool {
        self.writes.iter().any(|(line, body)| {
            line.ends_with(&format!("/snapshots/{name}"))
                && body["metadata"]["finalizers"] == json!([])
        })
    }

    /// The work spec of the Job that was created, if one was.
    pub(super) fn work_spec(&self) -> Option<Value> {
        let job = self.write("POST /apis/batch/v1/namespaces/billing/jobs")?;
        let env = &job["spec"]["template"]["spec"]["containers"][0]["env"];
        env.as_array()?.iter().find_map(|e| {
            let value = e["value"].as_str()?;
            serde_json::from_str::<Value>(value)
                .ok()
                .filter(|v| v.get("operation").is_some())
        })
    }
}
