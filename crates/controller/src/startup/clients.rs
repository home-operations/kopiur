//! The controller's three kube clients, built from one inferred config.

use kube::Client;
use kube::client::ClientBuilder;

use crate::config;
use crate::metrics::Metrics;

/// One inferred config, three clients (`ClientBuilder::try_from` is the
/// builder form of `Client::try_from`, so behavior is otherwise identical;
/// the only addition is the per-client request-metrics layer). Each `Client`
/// gets its own hyper connection pool, which is the whole point of splitting them:
/// - `client`: read/connect timeouts hardened (see the config consts — the
///   apiserver-outage fd fix). Every watch and reconcile rides this one.
/// - `exec_client`: same connect timeout but NO read timeout, used ONLY for
///   the hooks `workloadExec` attach — the exec WebSocket rides the same
///   timeout-wrapped connector as unary calls, and a read timeout would
///   kill any quiesce command that stays silent longer than the window.
/// - `election_client`: SHORT read timeout, used ONLY for the Lease. Keeping
///   it off the shared pool means lease renewals do not multiplex over the
///   same HTTP/2 connection as 51 watches, and the short idle timeout turns a
///   wedged connection into a fast transport error (which evicts it) instead
///   of a five-minute silent stall. This is the load-bearing half of the #319
///   fix — see KUBE_CLIENT_ELECTION_READ_TIMEOUT.
pub(super) struct KubeClients {
    pub(super) client: Client,
    pub(super) exec_client: Client,
    pub(super) election_client: Client,
}

impl KubeClients {
    /// Infer the kube config and build all three clients, each carrying its
    /// own `kopiur_kube_client_requests_total` layer (`main` / `exec` /
    /// `election`).
    pub(super) async fn build(metrics: &Metrics) -> anyhow::Result<Self> {
        let mut kube_config = kube::Config::infer().await?;
        kube_config.connect_timeout = Some(config::KUBE_CLIENT_CONNECT_TIMEOUT);
        kube_config.read_timeout = Some(config::KUBE_CLIENT_READ_TIMEOUT);
        let client = ClientBuilder::try_from(kube_config.clone())?
            .with_layer(&metrics.kube_client_layer("main"))
            .build();
        let mut exec_config = kube_config.clone();
        exec_config.read_timeout = None;
        let exec_client = ClientBuilder::try_from(exec_config)?
            .with_layer(&metrics.kube_client_layer("exec"))
            .build();
        let mut election_config = kube_config;
        election_config.read_timeout = Some(config::KUBE_CLIENT_ELECTION_READ_TIMEOUT);
        let election_client = ClientBuilder::try_from(election_config)?
            .with_layer(&metrics.kube_client_layer("election"))
            .build();
        Ok(KubeClients {
            client,
            exec_client,
            election_client,
        })
    }
}
