//! The CAS write: turn one observed Lease plus a [`decide`] verdict into the
//! matching create/replace call. Conflicts are `Ok(false)`, never errors.

use std::time::Duration;

use k8s_openapi::api::coordination::v1::Lease;
use k8s_openapi::apimachinery::pkg::apis::meta::v1::MicroTime;
use k8s_openapi::jiff::Timestamp;
use kube::api::{Api, ObjectMeta, PostParams};

use super::decision::{Decision, claimed_spec, decide};
use crate::config::LeaseTimings;

/// One decision → CAS-write attempt against an already-observed Lease.
/// `Ok(true)` iff this replica holds the Lease after the attempt. Conflicts
/// (another writer won the same race) are `Ok(false)`, not errors — the loop
/// re-observes and decides again.
pub(super) async fn act_on_observation(
    api: &Api<Lease>,
    lease_name: &str,
    identity: &str,
    observed: Option<Lease>,
    observed_unchanged_for: Duration,
    timings: LeaseTimings,
) -> kube::Result<bool> {
    let now = Timestamp::now();
    match observed {
        None => {
            let lease = Lease {
                metadata: ObjectMeta {
                    name: Some(lease_name.to_string()),
                    ..Default::default()
                },
                spec: Some(claimed_spec(identity, now, 1, timings.lease_duration)),
            };
            match api.create(&PostParams::default(), &lease).await {
                Ok(_) => Ok(true),
                // Another replica created it between our get and create.
                Err(kube::Error::Api(e)) if e.code == 409 => Ok(false),
                Err(e) => Err(e),
            }
        }
        Some(mut lease) => {
            let spec = lease.spec.clone().unwrap_or_default();
            let holder = spec.holder_identity.as_deref();
            match decide(
                holder,
                identity,
                observed_unchanged_for,
                timings.lease_duration,
            ) {
                Decision::Standby => Ok(false),
                Decision::Renew => {
                    let mut renewed = spec;
                    renewed.renew_time = Some(MicroTime(now));
                    lease.spec = Some(renewed);
                    match api
                        .replace(lease_name, &PostParams::default(), &lease)
                        .await
                    {
                        Ok(_) => Ok(true),
                        Err(kube::Error::Api(e)) if e.code == 409 => Ok(false),
                        Err(e) => Err(e),
                    }
                }
                Decision::Claim => {
                    let transitions = spec.lease_transitions.unwrap_or(0) + 1;
                    lease.spec = Some(claimed_spec(
                        identity,
                        now,
                        transitions,
                        timings.lease_duration,
                    ));
                    match api
                        .replace(lease_name, &PostParams::default(), &lease)
                        .await
                    {
                        Ok(_) => {
                            tracing::info!(
                                lease = lease_name,
                                identity,
                                transitions,
                                "claimed leader lease"
                            );
                            Ok(true)
                        }
                        // Lost the claim race to another replica.
                        Err(kube::Error::Api(e)) if e.code == 409 => Ok(false),
                        Err(e) => Err(e),
                    }
                }
            }
        }
    }
}
