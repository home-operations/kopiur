//! The leader-election side of startup: campaigning for the Lease, and the
//! process supervisor that turns a lost Lease into either a proven in-place
//! re-campaign or a fatal exit.

use std::future::Future;

use anyhow::Context as _;
use kube::Client;
use tokio::task::JoinHandle;

// SIGTERM (Kubernetes pod termination) or Ctrl-C, so `run` gets a graceful-shutdown
// branch (used to release the leader Lease on the way out).
use kopiur_serve::shutdown_signal;

use crate::config;
use crate::leader;
use crate::metrics::Metrics;

/// The Lease this replica won, and the renewal task keeping it. Present only
/// when leader election is on AND succeeded (not degraded).
pub(super) struct Held {
    le: config::LeaderElection,
    id: String,
    /// Completes only if the Lease is lost — see [`leader::spawn_renewal`].
    renewal: JoinHandle<leader::LeadershipLost>,
}

/// Leader election (--leader-elect): block until this replica holds the
/// Lease, then keep renewing it. Everything after this in [`super::run`] —
/// reconcilers, the shared informer, self-managed webhook TLS — is
/// leader-only work. The renewal task completes only if the Lease is lost;
/// that is fatal (exit, restart, re-elect) — see [`leader`] for why. A
/// missing-RBAC 403 degrades to no-election (`Acquired::Degraded`, loudly) so
/// a new image under an old chart — which stamps --leader-elect=true but
/// grants no leases RBAC — keeps running instead of crash-looping.
pub(super) async fn elect(
    election_client: &Client,
    config: &config::ControllerConfig,
    metrics: &Metrics,
) -> Option<Held> {
    let le = config.leader_election.as_ref()?;
    let identity = leader_identity();
    match leader::acquire(election_client, le, &identity, Some(metrics)).await {
        leader::Acquired::Leading => {}
        leader::Acquired::Degraded => return None,
    }
    let renewal = leader::spawn_renewal(
        election_client.clone(),
        le.clone(),
        identity.clone(),
        Some(metrics.clone()),
    );
    Some(Held {
        le: le.clone(),
        id: identity,
        renewal,
    })
}

/// Run the controllers and the HTTP server until one exits, shutdown is
/// signalled, or (when leading) the Lease is irrecoverably lost.
pub(super) async fn supervise(
    controllers: impl Future<Output = ()>,
    http_srv: JoinHandle<anyhow::Result<()>>,
    held: Option<Held>,
    election_client: &Client,
    metrics: &Metrics,
) -> anyhow::Result<()> {
    match held {
        Some(held) => {
            supervise_leading(controllers, http_srv, held, election_client, metrics).await
        }
        None => {
            supervise_unelected(controllers, http_srv).await;
            Ok(())
        }
    }
}

/// Without election (disabled or degraded): run until the controllers or the
/// HTTP server exit, or shutdown is signalled. Nothing to release.
async fn supervise_unelected(
    controllers: impl Future<Output = ()>,
    http_srv: JoinHandle<anyhow::Result<()>>,
) {
    tokio::select! {
        _ = controllers => log_controllers_exited(),
        r = http_srv => log_http_server_exited(&r),
        _ = shutdown_signal() => log_shutdown_signal(),
    }
}

/// The leading supervisor loop: a survivable renew failure re-enters the
/// select with a fresh renewal task instead of returning.
async fn supervise_leading(
    controllers: impl Future<Output = ()>,
    http_srv: JoinHandle<anyhow::Result<()>>,
    held: Held,
    election_client: &Client,
    metrics: &Metrics,
) -> anyhow::Result<()> {
    let Held { le, id, renewal } = held;
    // Pinned, not moved into `select!`: on a survivable loss we re-enter
    // the select rather than returning, and dropping these would tear
    // down every informer — the cold-start re-LIST this path exists to
    // avoid.
    tokio::pin!(controllers);
    tokio::pin!(http_srv);
    let mut renewal = renewal;

    loop {
        let joined = tokio::select! {
            _ = &mut controllers => { log_controllers_exited(); break; }
            r = &mut http_srv => { log_http_server_exited(&r); break; }
            joined = &mut renewal => joined,
            _ = shutdown_signal() => {
                release_on_shutdown(election_client, &le, &id).await;
                break;
            }
        };
        let lost = joined.context("the leader renewal task panicked")?;
        renewal = recover_or_exit(lost, election_client, &le, &id, metrics).await?;
    }
    Ok(())
}

/// One of the two terminal exits: every controller stream ended.
fn log_controllers_exited() {
    tracing::warn!("all controllers exited");
}

/// One of the two terminal exits: the probes/metrics HTTP server ended.
fn log_http_server_exited(r: &Result<anyhow::Result<()>, tokio::task::JoinError>) {
    tracing::warn!(?r, "http server exited");
}

/// Shutdown without a Lease to release.
fn log_shutdown_signal() {
    tracing::info!("shutdown signal received");
}

/// Graceful shutdown while leading: release the Lease so the successor claims
/// it immediately, instead of every rolling upgrade stalling reconciliation for
/// the full lease duration while the dead holder's Lease ages out.
async fn release_on_shutdown(election_client: &Client, le: &config::LeaderElection, id: &str) {
    tracing::info!("shutdown signal received; releasing leader lease");
    leader::release(election_client, le, id).await;
}

/// Decide what a lost Lease means: `Err` (exit to re-elect) unless the loss
/// was only of CONTACT and [`leader::reconfirm`] proves the Lease never left
/// our hands, in which case a fresh renewal task is returned.
async fn recover_or_exit(
    lost: leader::LeadershipLost,
    election_client: &Client,
    le: &config::LeaderElection,
    id: &str,
    metrics: &Metrics,
) -> anyhow::Result<JoinHandle<leader::LeadershipLost>> {
    match lost {
        // A peer verifiably holds the Lease. There is nothing to
        // re-take and continuing would be a split-brain
        // double-reconcile; exit non-zero and let the pod restart
        // into the standby path.
        leader::LeadershipLost::ToPeer { holder } => anyhow::bail!(
            "leader lease lost to {}; exiting to re-elect",
            holder.as_deref().unwrap_or("another replica")
        ),

        // We only lost CONTACT. If a peer exists it may already have
        // claimed the Lease, so exiting is the only safe move. If we
        // are provably alone there is nobody to split-brain with, and
        // restarting would cost a full cluster-wide re-LIST for
        // nothing — re-campaign in place instead.
        leader::LeadershipLost::RenewFailed {
            attempts,
            last_error,
            safe_until,
        } => {
            tracing::warn!(
                attempts,
                last_error = %last_error,
                "leader lease renewal failed; re-checking whether we still hold it"
            );
            // NOT `acquire`. The reconcilers are still running, so
            // standing by behind a peer — which is what acquire does
            // — would reconcile underneath whoever now leads, and do
            // it indefinitely. `reconfirm` instead PROVES the Lease
            // never left our hands (any takeover overwrites
            // holderIdentity, and we wrote nothing meanwhile).
            //
            // `safe_until` is the instant a standby may first claim,
            // measured from our last SUCCESSFUL renew — NOT a fresh
            // interval from now. The failed round already spent most
            // of it, so only the const-asserted margin is left. A
            // fresh interval would run past the point the invariant
            // protects, which is the whole thing it exists to stop.
            match leader::reconfirm(election_client, le, id, safe_until).await {
                leader::Reconfirmed::StillOurs => Ok(leader::spawn_renewal(
                    election_client.clone(),
                    le.clone(),
                    id.to_string(),
                    Some(metrics.clone()),
                )),
                leader::Reconfirmed::Lost(why) => anyhow::bail!(
                    "leader lease lost after {attempts} failed renewal(s) \
                     ({last_error}): {why}; exiting to re-elect"
                ),
            }
        }
    }
}

/// This replica's leader-election identity: the pod name (`HOSTNAME`, set by
/// the kubelet), falling back to a pid-suffixed name for off-cluster runs so
/// two local processes never share an identity.
fn leader_identity() -> String {
    std::env::var("HOSTNAME")
        .ok()
        .filter(|h| !h.is_empty())
        .unwrap_or_else(|| format!("kopiur-controller-{}", std::process::id()))
}
