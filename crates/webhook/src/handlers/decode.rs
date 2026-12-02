//! Decode helpers: pull the admitted object, its typed spec, and the OLD
//! object's spec/status out of an `AdmissionRequest`.

use crate::error::{AdmissionError, AdmissionResult};
use kube::core::DynamicObject;
use kube::core::admission::AdmissionRequest;
use serde_json::Value;

// --- decode helpers ---------------------------------------------------------

/// Extract the incoming object from the request, denying if absent.
///
/// Note: a `DynamicObject` splits the wire object into `metadata` (typed
/// [`ObjectMeta`](k8s_openapi::apimachinery::pkg::apis::meta::v1::ObjectMeta)) and `data` (everything else: `spec`, `status`). `apiVersion`/
/// `kind` land in `types`. So spec lives in `obj.data["spec"]` and labels/finalizers
/// live in `obj.metadata`, NOT in `data`.
pub(super) fn raw_object(req: &AdmissionRequest<DynamicObject>) -> AdmissionResult<&DynamicObject> {
    match &req.object {
        Some(obj) => Ok(obj),
        None => Err(AdmissionError::MissingObject),
    }
}

/// Decode `obj`'s typed spec `T` (see [`decode_spec`]), mapping a failure to
/// [`AdmissionError::SpecDecode`] labelled with the admitted `kind`.
pub(super) fn decode_object_spec<T: serde::de::DeserializeOwned>(
    obj: &DynamicObject,
    kind: &'static str,
) -> AdmissionResult<T> {
    decode_spec(&obj.data).map_err(|source| AdmissionError::SpecDecode { kind, source })
}

/// The admitted object's name: `metadata.name`, else the request's `name`.
pub(super) fn object_name<'a>(
    req: &'a AdmissionRequest<DynamicObject>,
    obj: &'a DynamicObject,
) -> &'a str {
    obj.metadata.name.as_deref().unwrap_or(req.name.as_str())
}

/// The admitted object's effective namespace: `metadata.namespace`, else the
/// request's `namespace`, else `""` (cluster-scoped).
pub(super) fn object_namespace<'a>(
    req: &'a AdmissionRequest<DynamicObject>,
    obj: &'a DynamicObject,
) -> &'a str {
    obj.metadata
        .namespace
        .as_deref()
        .or(req.namespace.as_deref())
        .unwrap_or_default()
}

/// Deserialize `object.data["spec"]` into a typed spec `T`. A missing `spec`
/// deserializes from `null`/`{}` so specs that are entirely optional (e.g. a
/// discovered `Snapshot`) still decode.
pub(super) fn decode_spec<T: serde::de::DeserializeOwned>(
    data: &Value,
) -> Result<T, serde_json::Error> {
    let spec = data
        .get("spec")
        .cloned()
        .unwrap_or(Value::Object(Default::default()));
    serde_json::from_value(spec)
}

/// Decode the OLD object's typed spec `T` from an UPDATE admission request, if
/// present. `None` for CREATE (no old object) or when the old object carries no
/// decodable spec. Used by the create-time-immutability checks (ADR-0005 §7), which
/// only run on UPDATE.
pub(super) fn decode_old_spec<T: serde::de::DeserializeOwned>(
    req: &AdmissionRequest<DynamicObject>,
) -> Option<T> {
    let old = req.old_object.as_ref()?;
    decode_spec(&old.data).ok()
}

/// Decode the OLD object's typed `status` `T` from an UPDATE admission request. The
/// status subresource is part of the stored object the API server sends as
/// `oldObject`, so it is present once the controller has written it. A missing
/// `status` decodes from `{}` (every status field is optional), yielding the default —
/// used by the fork-on-edit guard to read the previously-pinned identity + history.
pub(super) fn decode_old_status<T: serde::de::DeserializeOwned>(
    req: &AdmissionRequest<DynamicObject>,
) -> Option<T> {
    let old = req.old_object.as_ref()?;
    let status = old
        .data
        .get("status")
        .cloned()
        .unwrap_or(Value::Object(Default::default()));
    serde_json::from_value(status).ok()
}
