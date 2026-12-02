//! Test-only builders for `AdmissionReview` envelopes, shared by every webhook
//! test module. (The mock kube clients live in the `kopiur-testkit` crate.)
//!
//! `crates/webhook/tests/integration.rs` cannot see `#[cfg(test)]` items, so it
//! keeps its own envelope.

use kube::core::DynamicObject;
use kube::core::admission::{AdmissionRequest, AdmissionReview};
use serde_json::{Map, Value, json};

const GROUP: &str = "kopiur.home-operations.com";
const VERSION: &str = "v1alpha1";
const API_VERSION: &str = "kopiur.home-operations.com/v1alpha1";

/// An `AdmissionReview` the way the API server sends one, built up from a
/// CREATE/UPDATE of one kopiur kind. Render with [`Review::json`] (raw body,
/// e.g. for the router) or [`Review::request`] (the typed request `dispatch`
/// takes).
#[derive(Debug, Clone)]
pub(crate) struct Review {
    kind: String,
    resource: String,
    operation: &'static str,
    uid: String,
    name: String,
    namespace: Option<String>,
    metadata: Map<String, Value>,
    spec: Value,
    old: Option<(Value, Option<Value>)>,
}

impl Review {
    /// A CREATE of `kind` `name` (in `namespace`; `None` = cluster-scoped)
    /// carrying `spec`. Defaults: uid `test-uid`, resource `repositories`
    /// (dispatch keys on `kind`, never on the resource).
    pub(crate) fn create(kind: &str, name: &str, namespace: Option<&str>, spec: Value) -> Self {
        Self {
            kind: kind.to_string(),
            resource: "repositories".to_string(),
            operation: "CREATE",
            uid: "test-uid".to_string(),
            name: name.to_string(),
            namespace: namespace.map(str::to_string),
            metadata: Map::new(),
            spec,
            old: None,
        }
    }

    /// An UPDATE of `kind` `name` from `old_spec` to `new_spec`. The
    /// `oldObject` carries only name/namespace metadata (plus a status when
    /// [`Review::old_status`] is set).
    pub(crate) fn update(
        kind: &str,
        name: &str,
        namespace: Option<&str>,
        new_spec: Value,
        old_spec: Value,
    ) -> Self {
        Self {
            operation: "UPDATE",
            old: Some((old_spec, None)),
            ..Self::create(kind, name, namespace, new_spec)
        }
    }

    /// The request's `resource.resource` (plural).
    pub(crate) fn resource(mut self, resource: &str) -> Self {
        self.resource = resource.to_string();
        self
    }

    /// The request uid.
    pub(crate) fn uid(mut self, uid: &str) -> Self {
        self.uid = uid.to_string();
        self
    }

    /// The new object's `metadata.annotations`.
    pub(crate) fn annotations(self, annotations: Value) -> Self {
        self.meta("annotations", annotations)
    }

    /// The new object's `metadata.labels`.
    pub(crate) fn labels(self, labels: Value) -> Self {
        self.meta("labels", labels)
    }

    /// The `oldObject.status` (UPDATE only).
    pub(crate) fn old_status(mut self, status: Value) -> Self {
        let (_, slot) = self
            .old
            .as_mut()
            .expect("old_status: only an UPDATE review has an oldObject");
        *slot = Some(status);
        self
    }

    fn meta(mut self, key: &str, value: Value) -> Self {
        self.metadata.insert(key.to_string(), value);
        self
    }

    fn base_metadata(&self) -> Map<String, Value> {
        let mut m = Map::new();
        m.insert("name".into(), json!(self.name));
        if let Some(ns) = &self.namespace {
            m.insert("namespace".into(), json!(ns));
        }
        m
    }

    /// The raw `AdmissionReview` JSON body.
    pub(crate) fn json(&self) -> Value {
        let mut metadata = self.base_metadata();
        metadata.extend(self.metadata.clone());
        let mut request = json!({
            "uid": self.uid,
            "kind": { "group": GROUP, "version": VERSION, "kind": self.kind },
            "resource": { "group": GROUP, "version": VERSION, "resource": self.resource },
            "name": self.name,
            "operation": self.operation,
            "userInfo": { "username": "tester" },
            "object": {
                "apiVersion": API_VERSION,
                "kind": self.kind,
                "metadata": metadata,
                "spec": self.spec,
            },
        });
        if let Some(ns) = &self.namespace {
            request["namespace"] = json!(ns);
        }
        if let Some((old_spec, old_status)) = &self.old {
            let mut old = json!({
                "apiVersion": API_VERSION,
                "kind": self.kind,
                "metadata": self.base_metadata(),
                "spec": old_spec,
            });
            if let Some(status) = old_status {
                old["status"] = status.clone();
            }
            request["oldObject"] = old;
        }
        json!({
            "apiVersion": "admission.k8s.io/v1",
            "kind": "AdmissionReview",
            "request": request,
        })
    }

    /// The typed request, decoded from [`Review::json`] exactly as the
    /// router decodes a real body.
    pub(crate) fn request(&self) -> AdmissionRequest<DynamicObject> {
        let review: AdmissionReview<DynamicObject> =
            serde_json::from_value(self.json()).expect("test AdmissionReview decodes");
        review
            .try_into()
            .expect("test AdmissionReview carries a request")
    }
}
