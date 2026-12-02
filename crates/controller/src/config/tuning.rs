//! Internal, non-configurable runtime tunables: kube client timeouts, the
//! failure-Event publish bounds, the kopia subprocess timeout, and the
//! self-managed webhook TLS cadence.

/// Read timeout for the shared kube client. kube (4.0+, still in 5.0) defaults `read_timeout`
/// to `None`, so a connection that stalls after establishing (the OOM-flapping
/// apiserver's signature) held its fd until TCP gave up. MUST exceed the watch
/// long-poll window — kube-runtime requests 290s server-side watch timeouts
/// and applies its own 290+5s client idle timeout — or every healthy-but-quiet
/// watch stream would be killed mid-cycle. 295s effective window + 10s
/// headroom. NOTE: the hooks `workloadExec` stream is exempt (it rides
/// [`crate::context::Context::exec_client`], which carries no read timeout) —
/// a quiesce command that is silent for >305s is legitimate there.
pub const KUBE_CLIENT_READ_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(305);

/// Read timeout for the DEDICATED leader-election client.
///
/// Election traffic must not ride [`KUBE_CLIENT_READ_TIMEOUT`]. That value is
/// sized for watch long-polls (305s), and `read_timeout` in hyper-timeout is an
/// IDLE timeout on the connection — so on the shared client a wedged HTTP/2
/// connection stays in hyper's pool, silently swallowing requests, for five
/// minutes. Every kopiur request multiplexes over that one connection, lease
/// renewals included: issue #319's "stalled past the renew deadline" storms were
/// renewals queued onto a connection the apiserver had already stopped
/// answering, which is why a FRESH process re-elected in ~12ms.
///
/// Wrapping the renew in a `tokio::time::timeout` cannot fix that — dropping the
/// request future leaves the poisoned connection in the pool, so the retry lands
/// right back on it. Only a TRANSPORT error evicts a connection, and this
/// timeout is what produces one.
///
/// 5s: lease ops are single small round trips and never long-poll, and the
/// renew cadence (`leader::RENEW_PERIOD`, 2s) keeps a healthy connection well
/// inside the idle window. Must stay > RENEW_PERIOD or healthy connections churn.
pub const KUBE_CLIENT_ELECTION_READ_TIMEOUT: std::time::Duration =
    std::time::Duration::from_secs(5);

/// Connect timeout for the shared kube client (kube 5.0 default: 30s). During
/// the apiserver outage each blackholed connect pinned an fd for the full 30s
/// — the dominant per-fd hold time. In-cluster the apiserver is one ClusterIP
/// hop and a healthy accept is milliseconds; 5s tolerates real blips while
/// cutting the worst-case hold 6×. A too-slow control plane surfaces as a
/// Transient requeue, exactly like today.
pub const KUBE_CLIENT_CONNECT_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(5);

/// Cap on concurrently in-flight reconcile-failure Event publishes, process
/// wide. The error policy's publish is fire-and-forget; during an apiserver
/// outage EVERY reconcile fails at once and an unbounded spawn-per-failure was
/// one of the fd-exhaustion amplifiers (each publish opens a socket to the
/// dead endpoint). Failure Events are best-effort observability with
/// Recorder-side series aggregation, so dropping repeats under saturation
/// loses almost nothing; 16 is far above any healthy cluster's concurrent
/// failure-publish rate. Saturation DROPS (debug log + metric), never queues.
pub const MAX_INFLIGHT_FAILURE_EVENT_PUBLISHES: usize = 16;

/// Deadline for a single reconcile-failure Event publish. Bounds the permit
/// (and socket) HOLD TIME — the orthogonal dimension to
/// [`MAX_INFLIGHT_FAILURE_EVENT_PUBLISHES`]'s count bound: a half-alive
/// apiserver can accept the connection and then stall, which would otherwise
/// pin permits until the client write timeout (295s) and silently shrink the
/// pool to zero. A healthy Event POST completes in milliseconds; 10s is
/// generous.
pub const FAILURE_EVENT_PUBLISH_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(10);

/// Timeout for the controller's short in-process kopia subprocess ops (repo
/// connect-validate, catalog `snapshot list`, finalizer `snapshot delete` —
/// long work runs in mover Jobs). Previously unbounded: a hung backend (dead
/// NFS mount, stuck object store) blocked the subprocess in IO indefinitely
/// and pinned its reconcile slot forever. With the per-controller reconcile
/// cap ([`RECONCILE_CONCURRENCY_ENV`]) a few such hangs would starve a whole
/// controller, so the cap and this bound exist together. 120s is generous for
/// ops that normally complete in seconds, even against a cold/slow backend; a
/// timeout surfaces as a retryable kopia error (Transient requeue).
pub const KOPIA_SUBPROCESS_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(120);

/// Steady-state cadence for re-checking the webhook cert for rotation and
/// re-asserting the `caBundle`. The leaf is long-lived and renewed well before
/// expiry, so a slow cadence is ample once the cert is established.
pub const WEBHOOK_TLS_RECONCILE_INTERVAL: std::time::Duration =
    std::time::Duration::from_secs(12 * 60 * 60);

/// Retry cadence while webhook TLS setup is still failing (e.g. the webhook
/// configurations aren't registered yet at boot). Fast enough that admission
/// becomes trusted within seconds of the configs appearing, without busy-looping.
pub const WEBHOOK_TLS_RETRY_INTERVAL: std::time::Duration = std::time::Duration::from_secs(30);
