//! The production reviewer: posting a `SubjectAccessReview` and reading its
//! answer, failing closed.

use std::sync::Arc;

use futures::future::BoxFuture;
use k8s_openapi::api::authorization::v1::{
    ResourceAttributes, SubjectAccessReview, SubjectAccessReviewSpec,
};
use kube::api::{Api, PostParams};

use kopiur_ops::{OpsError, classify_kube};

use super::SarKey;
use super::decisions::Reviewer;

/// The production [`Reviewer`]: post the review to the apiserver.
pub(super) fn apiserver_reviewer(client: kube::Client) -> Reviewer {
    Arc::new(move |key: SarKey| {
        let client = client.clone();
        Box::pin(async move {
            let review = SubjectAccessReview {
                metadata: Default::default(),
                spec: SubjectAccessReviewSpec {
                    user: Some(key.user.clone()),
                    // Omitted rather than sent empty: an empty list and an
                    // absent one mean the same thing to the apiserver, and
                    // omitting keeps the request identical to what
                    // impersonation would assert.
                    groups: (!key.groups.is_empty()).then(|| key.groups.clone()),
                    extra: (!key.extra.is_empty()).then(|| key.extra.clone()),
                    resource_attributes: Some(ResourceAttributes {
                        verb: Some(key.verb.to_owned()),
                        group: Some(key.group.to_owned()),
                        resource: Some(key.resource.to_owned()),
                        namespace: key.namespace.clone(),
                        name: key.name.clone(),
                        ..Default::default()
                    }),
                    ..Default::default()
                },
                status: None,
            };

            let api: Api<SubjectAccessReview> = Api::all(client);
            let reviewed = api
                .create(&PostParams::default(), &review)
                .await
                .map_err(|e| {
                    classify_kube(
                        "create",
                        "SubjectAccessReview",
                        "subjectaccessreviews",
                        None,
                        None,
                        e,
                    )
                })?;

            Ok(decision(reviewed.status.as_ref()))
        }) as BoxFuture<'static, Result<bool, OpsError>>
    })
}

/// Read a `SubjectAccessReviewStatus` as a yes-or-no, failing closed.
///
/// Kubernetes lets an authorizer answer three ways: allow, explicit deny, or no
/// opinion (`allowed: false, denied: false`). Only the first is an allow. An
/// explicit `denied` alongside `allowed` is contradictory and is read as a deny,
/// and an absent status — which the apiserver does not produce, but a proxy or a
/// mock might — is also a deny.
pub(super) fn decision(
    status: Option<&k8s_openapi::api::authorization::v1::SubjectAccessReviewStatus>,
) -> bool {
    match status {
        Some(s) => s.allowed && !s.denied.unwrap_or(false),
        None => false,
    }
}
