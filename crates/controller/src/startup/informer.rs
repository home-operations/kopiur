//! The shared, reflector-backed Maintenance informer.

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use futures::StreamExt;
use kube::runtime::reflector::Store;
use kube::runtime::{WatchStreamExt, reflector, watcher};
use kube::{Api, Client};

use kopiur_api::Maintenance;

use crate::config::WatchScope;
use crate::controllers::{scoped_api, watcher_config};
use crate::metrics::Metrics;

/// Shared Maintenance informer: a single reflector-backed cache the
/// Repository/ClusterRepository reconcilers read to answer "is a Maintenance
/// configured for me?" without an `Api::list` per reconcile. We drive the
/// reflector stream ourselves in a spawned task (a standalone `Store`'s
/// `wait_until_ready()` does NOT drive the underlying watch — kube requires the
/// reflector stream to be polled separately), and flip `maintenance_synced`
/// once the initial list completes so a cold cache never yields a false
/// "not configured" warning on startup.
///
/// Returns the store reader and the synced flag, both handed to the `Context`.
pub(super) fn spawn_maintenance_informer(
    client: &Client,
    watch_scope: &WatchScope,
    streaming_lists: bool,
    metrics: &Metrics,
) -> (Store<Maintenance>, Arc<AtomicBool>) {
    let (maintenance_store, maintenance_writer) = reflector::store::<Maintenance>();
    let maintenance_synced = Arc::new(AtomicBool::new(false));
    let reader = maintenance_store.clone();
    let synced = maintenance_synced.clone();
    let api: Api<Maintenance> = scoped_api(client, watch_scope);
    let informer_cfg = watcher_config(streaming_lists);
    let informer_metrics = metrics.clone();
    tokio::spawn(async move {
        // Flip the flag as soon as the reflector reports its first sync.
        let mark_ready = async move {
            if reader.wait_until_ready().await.is_ok() {
                synced.store(true, Ordering::Relaxed);
                tracing::info!("maintenance informer cache synced");
            } else {
                tracing::warn!("maintenance informer writer dropped before sync");
            }
        };
        // Drive the watch → reflector store forever (with backoff on errors).
        let drive = async move {
            let stream = reflector(maintenance_writer, watcher(api, informer_cfg))
                .default_backoff()
                .touched_objects();
            futures::pin_mut!(stream);
            while let Some(ev) = stream.next().await {
                if let Err(e) = ev {
                    // Loud + counted (issue #382): a watch error means this
                    // watcher backs off and restarts — sustained churn here
                    // used to be invisible below the debug log level, with
                    // no /metrics signal at all.
                    informer_metrics.inc_watcher_restart("Maintenance");
                    tracing::warn!(
                        error = %e,
                        "maintenance informer watch error; backing off and restarting the watch"
                    );
                }
            }
        };
        tokio::join!(mark_ready, drive);
    });
    (maintenance_store, maintenance_synced)
}
