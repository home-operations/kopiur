//! Cluster IO: listing VolSync objects and server-side applying the translated
//! manifests (`--apply`).

use kube::api::{Api, DynamicObject, GroupVersionKind, ListParams, Patch, PatchParams};
use kube::discovery::ApiResource;

use super::has_placeholder;
use super::io::{RawVolsync, VolsyncKind};
use crate::context::KubeCtx;
use crate::error::{CliError, classify_kube};

pub(super) fn volsync_api(ctx: &KubeCtx, kind: &str) -> Api<DynamicObject> {
    let gvk = GroupVersionKind::gvk("volsync.backube", "v1alpha1", kind);
    let resource = ApiResource::from_gvk(&gvk);
    Api::namespaced_with(ctx.client.clone(), &ctx.namespace, &resource)
}

/// List one VolSync kind from the cluster as namespace-tagged [`RawVolsync`].
pub(super) async fn list_raw(
    ctx: &KubeCtx,
    kind: VolsyncKind,
) -> Result<Vec<RawVolsync>, CliError> {
    let (kind_str, plural) = match kind {
        VolsyncKind::Source => ("ReplicationSource", "replicationsources"),
        VolsyncKind::Destination => ("ReplicationDestination", "replicationdestinations"),
    };
    let listed = volsync_api(ctx, kind_str)
        .list(&ListParams::default())
        .await
        .map_err(|e| match &e {
            kube::Error::Api(ae) if ae.code == 404 && kind == VolsyncKind::Source => {
                CliError::MigrationInput {
                    what: "the cluster has no volsync.backube/v1alpha1 ReplicationSource resource"
                        .into(),
                    fix:
                        "is VolSync installed on this cluster? Nothing to migrate without its CRDs"
                            .into(),
                }
            }
            _ => classify_kube("list", kind_str, plural, Some(&ctx.namespace), None, e).into(),
        })?;
    Ok(listed
        .items
        .into_iter()
        .map(|o| RawVolsync {
            kind,
            namespace: ctx.namespace.clone(),
            name: o.metadata.name.clone().unwrap_or_default(),
            spec: o
                .data
                .get("spec")
                .cloned()
                .unwrap_or(serde_json::Value::Null),
        })
        .collect())
}

/// Server-side apply the translated objects (`--apply`), refusing while any
/// still carries a REPLACE_ME placeholder.
pub(super) async fn apply_objects(
    ctx: &KubeCtx,
    flat: &[serde_json::Value],
) -> Result<(), CliError> {
    if has_placeholder(flat) {
        return Err(CliError::MigrationInput {
            what: "the translated manifests still contain REPLACE_ME placeholders".into(),
            fix: "run without --apply, fill in the placeholders, then `kubectl apply -f` \
                  the output"
                .into(),
        });
    }
    let params = PatchParams::apply(crate::consts::FIELD_MANAGER);
    for obj in flat {
        let kind = obj["kind"].as_str().unwrap_or("?");
        let name = obj["metadata"]["name"].as_str().unwrap_or("?");
        let obj_ns = obj["metadata"]["namespace"]
            .as_str()
            .unwrap_or(&ctx.namespace);
        let gvk = match obj["apiVersion"].as_str().unwrap_or_default() {
            "v1" => GroupVersionKind::gvk("", "v1", kind),
            _ => GroupVersionKind::gvk(kopiur_api::GROUP, kopiur_api::VERSION, kind),
        };
        let resource = ApiResource::from_gvk(&gvk);
        let api: Api<DynamicObject> = Api::namespaced_with(ctx.client.clone(), obj_ns, &resource);
        api.patch(name, &params, &Patch::Apply(obj.clone()))
            .await
            .map_err(|e| {
                classify_kube(
                    "patch",
                    "translated object",
                    "objects",
                    Some(obj_ns),
                    Some(name),
                    e,
                )
            })?;
        eprintln!("applied {kind}/{name}");
    }
    Ok(())
}
