//! The connect funnel: every flow that owns its connect opens the repository
//! and applies its throttle as ONE operation ([`connect_and_throttle`]), plus
//! what the run connects with ([`PreparedConnect`]: staged file-based credentials,
//! or a kopia server's login).

use std::path::PathBuf;

use kopiur_api::repository::CatalogVisibility;
use kopiur_kopia::{
    ConnectSpec, DirectClient, DirectReadClient, DirectRoute, KopiaClient, KopiaError, ReadSession,
    Route, ServerRoute, WriteSession,
};
use tracing::info;

use kopiur_mover::bootstrap::BootstrapResult;
use kopiur_mover::credentials;
use kopiur_mover::error::{KopiaOp, MoverError, Result, ServerRunError};
use kopiur_mover::server_ca::stage_ca_bundle;
use kopiur_mover::workspec::{
    MoverWorkSpec, RepositoryAccess, RepositoryConnect, ServerConnectSpec, ThrottleSpec,
};

/// Why a repository connection is not usable for work: it never opened, or it
/// opened UNCAPPED. The two are different facts and some callers must tell them
/// apart: bootstrap's [`bootstrap_connect_probe`] reads a `Connect` failure to
/// decide whether this backend holds a repository, is uninitialized (create/seed
/// it), or is simply unreachable. A throttle failure says nothing about any of
/// that — folding it into the connect error would let a `NotFound`-classified
/// throttle failure be read as "empty backend" and initialize a repository.
/// Generic over the calling flow's connect op label.
pub(crate) enum ConnectFailure {
    /// `repository connect` itself failed.
    Connect(KopiaError),
    /// The connection opened, but `repository throttle set` failed
    /// ([`KopiaOp::ThrottleSet`]).
    Throttle(KopiaError),
}

impl ConnectFailure {
    /// The failing invocation and its kopia error, with a connect failure
    /// labeled by the CALLING flow's connect op (`MaintenanceConnect`,
    /// `VerifyConnect`, `ReplicateConnect`, …) and a throttle failure by
    /// [`KopiaOp::ThrottleSet`], so a status block always names the invocation
    /// that actually failed.
    pub(crate) fn into_kopia(self, connect_op: KopiaOp) -> (KopiaOp, KopiaError) {
        match self {
            ConnectFailure::Connect(source) => (connect_op, source),
            ConnectFailure::Throttle(source) => (KopiaOp::ThrottleSet, source),
        }
    }

    /// [`Self::into_kopia`] as the typed mover failure.
    pub(crate) fn into_mover_error(self, connect_op: KopiaOp) -> MoverError {
        let (op, source) = self.into_kopia(connect_op);
        MoverError::Kopia { op, source }
    }

    /// The terminal [`BootstrapResult`] this failure reports to the controller:
    /// a connect failure as the bare (unlabeled) kopia failure the probe
    /// classifies, a throttle failure labeled [`KopiaOp::ThrottleSet`].
    pub(crate) fn into_bootstrap_result(self) -> BootstrapResult {
        match self {
            ConnectFailure::Connect(e) => BootstrapResult::failed(&e),
            ConnectFailure::Throttle(source) => {
                BootstrapResult::from_mover_error(&MoverError::Kopia {
                    op: KopiaOp::ThrottleSet,
                    source,
                })
            }
        }
    }
}

/// A connection opened with an access only known at run time
/// ([`open_and_throttle`], [`open_server`]). Flows whose access is fixed get the
/// session itself.
pub(crate) enum OpenRepository<R: Route = DirectRoute> {
    /// Connected read-write.
    ReadWrite(WriteSession<R>),
    /// Connected `--readonly`. It is the session's type that keeps a run from
    /// writing: a kopia server ignores the flag.
    ReadOnly(ReadSession<R>),
}

/// A connection by either route, for the flows that work through both ([`open`]).
pub(crate) enum OpenRoute {
    /// The repository's storage is open.
    Direct(OpenRepository<DirectRoute>),
    /// Logged in to a kopia server.
    Server(OpenRepository<ServerRoute>),
}

/// What a flow that works through both routes needs to know about the one it has.
/// Read off the session's type, so it cannot be passed wrongly.
pub(crate) trait FlowRoute: Route {
    /// Whether a snapshot missing from a listing is gone.
    const VISIBILITY: CatalogVisibility;
}

impl FlowRoute for DirectRoute {
    const VISIBILITY: CatalogVisibility = CatalogVisibility::Full;
}

impl FlowRoute for ServerRoute {
    const VISIBILITY: CatalogVisibility = CatalogVisibility::AclScoped;
}

impl<R: Route> OpenRepository<R> {
    /// The verbs both accesses allow.
    pub(crate) fn reader(&self) -> &ReadSession<R> {
        match self {
            OpenRepository::ReadWrite(session) => session,
            OpenRepository::ReadOnly(session) => session,
        }
    }
}

/// Open a repository connection **and** apply its throttle, as ONE operation.
///
/// This is the funnel every flow that owns its own connect goes through (the
/// generic `run()` arm, maintenance, verify, replicate, a seed's local
/// repository, and every bootstrap connect — probe, post-create reconnect,
/// post-seed reconnect — whose [`ConnectFailure::Connect`] additionally feeds a
/// create-vs-seed verdict). The bootstrap `--readonly` probe is throttled too:
/// `throttle set` is accepted on a read-only connect (see
/// [`apply_repository_throttle`]), and a bootstrap's catalog scan reads real
/// backend traffic that a capped link must not carry unthrottled.
///
/// **Why a funnel rather than two calls.** #374 was not a missing feature, it
/// was six remembered call sites: `repository_connect` and `throttle set` were
/// separate steps, so a flow could — and did — do the first and forget the
/// second, and every test still passed because the run succeeded uncapped.
/// Fusing them means a future flow cannot obtain a connection without also
/// obtaining its cap. `connect_funnel_is_the_only_way_flows_connect` (in
/// `src/tests/throttle_tests.rs`) makes an attempt to bypass it loud.
///
/// The connection mode is chosen by every caller rather than defaulted: a
/// read-only volume under a read-write connect fails reads once kopia's manifest
/// auto-compaction kicks in (see [`RepositoryAccess`]), so each flow states which
/// one it is, by calling this, [`connect_read_only_and_throttle`] or
/// [`open_and_throttle`].
pub(crate) async fn connect_and_throttle(
    client: &KopiaClient,
    connect: &ConnectSpec,
    cache: kopiur_kopia::CacheTuning,
    throttle: &ThrottleSpec,
) -> std::result::Result<DirectClient, ConnectFailure> {
    let session = client
        .repository_connect(connect, cache)
        .await
        .map_err(ConnectFailure::Connect)?;
    repository_throttle_set(&session, throttle)
        .await
        .map_err(ConnectFailure::Throttle)?;
    Ok(session)
}

/// [`connect_and_throttle`] for a run that only reads.
async fn connect_read_only_and_throttle(
    client: &KopiaClient,
    connect: &ConnectSpec,
    cache: kopiur_kopia::CacheTuning,
    throttle: &ThrottleSpec,
) -> std::result::Result<DirectReadClient, ConnectFailure> {
    let session = client
        .repository_connect_readonly(connect, cache)
        .await
        .map_err(ConnectFailure::Connect)?;
    repository_throttle_set(&session, throttle)
        .await
        .map_err(ConnectFailure::Throttle)?;
    Ok(session)
}

/// [`connect_and_throttle`] with the access the work spec asks for.
pub(crate) async fn open_and_throttle(
    client: &KopiaClient,
    connect: &ConnectSpec,
    cache: kopiur_kopia::CacheTuning,
    throttle: &ThrottleSpec,
    access: RepositoryAccess,
) -> std::result::Result<OpenRepository, ConnectFailure> {
    match access {
        RepositoryAccess::ReadWrite => connect_and_throttle(client, connect, cache, throttle)
            .await
            .map(OpenRepository::ReadWrite),
        RepositoryAccess::ReadOnly => {
            connect_read_only_and_throttle(client, connect, cache, throttle)
                .await
                .map(OpenRepository::ReadOnly)
        }
    }
}

/// Log in to a kopia server with `access`, or only for reading when the repository is
/// `mode: ReadOnly`.
///
/// Part of the funnel although it applies no throttle: kopia has none on a server
/// connection, and [`prepare_connect`] has already refused a run that asks for one.
pub(crate) async fn open_server(
    client: &KopiaClient,
    server: &ServerConnectSpec,
    cache: kopiur_kopia::CacheTuning,
    access: RepositoryAccess,
) -> std::result::Result<OpenRepository<ServerRoute>, ConnectFailure> {
    let connect = server.to_kopia();
    if !server.mode().allows_writes() || access.connects_read_only() {
        client
            .repository_connect_server_readonly(&connect, cache)
            .await
            .map(OpenRepository::ReadOnly)
    } else {
        client
            .repository_connect_server(&connect, cache)
            .await
            .map(OpenRepository::ReadWrite)
    }
    .map_err(ConnectFailure::Connect)
}

/// Open the run's repository by whichever route it has, with its operation's access.
pub(crate) async fn open(
    client: &KopiaClient,
    connect: &PreparedConnect,
    spec: &MoverWorkSpec,
) -> std::result::Result<OpenRoute, ConnectFailure> {
    let access = spec.operation.repository_access();
    match connect {
        PreparedConnect::Direct(connect) => {
            open_and_throttle(client, connect, spec.cache, &spec.throttle, access)
                .await
                .map(OpenRoute::Direct)
        }
        PreparedConnect::Server(server) => open_server(client, server, spec.cache, access)
            .await
            .map(OpenRoute::Server),
    }
}

/// Apply the work spec's [`ThrottleSpec`] (`moverDefaults.throttle`, ADR-0005
/// §13(e)) to the repository connection the caller just opened.
///
/// **The invariant: every mover flow that connects a repository applies the
/// throttle to that connection.** Reached through the one funnel —
/// [`connect_and_throttle`] — never by a flow
/// remembering to call this itself. #374 shipped because the `throttle set`
/// lived in ONE connect arm of `run()`, while bootstrap, seed, maintenance,
/// verify and replicate each open their own connection — so a cap the user
/// configured and the controller faithfully put on the wire was inert for all
/// of them. kopia's limits are per-CONNECTION (persisted into that connection's
/// client config), so a second connect under a second config needs its own
/// call; there is no repository-wide setting to inherit.
///
/// The connects that do NOT go through a funnel, each for a stated reason —
/// keep this list in step with `connect_funnel_is_the_only_way_flows_connect`:
///
/// * **`kopiur-mover serve`** (the browse/UI kopia server) runs off a
///   [`ServerWorkSpec`], which carries no throttle field at all. Nothing to
///   apply until that wire type grows one.
/// * **browse session** — its work spec is built by the CLI with
///   `throttle: Default::default()`, so `spec.throttle` is structurally always
///   empty; capping it means teaching the CLI to resolve `moverDefaults` first.
/// * **snapshot-replication source and destination** — a dual connect under two
///   kopia configs, so ONE funnel call cannot serve both: each side is connected
///   directly and then throttled in place from its own resolved block (the work
///   spec's `throttle` for the source, the op's `destinationThrottle` for the
///   destination). Both applications are terminal, via the flow's `srepl_terminal`.
/// * **a seed's SOURCE (replica) connect** — same shape: the seed holds its own
///   repository and the replica open at once under two kopia configs, so the
///   replica is connected directly and then throttled in place from the op's
///   `replicaThrottle`. Terminal, and reported as the bootstrap's failure.
/// * **a kopia server** ([`open_server`]) — kopia cannot throttle a connection to
///   one, so a run that asks for it ends in [`prepare_connect`] instead.
///
/// No limits set → no kopia process is spawned (the common case stays free).
///
/// A failure is TERMINAL for the run, never best-effort: continuing would
/// saturate exactly the link the user capped, which is worse than not running.
///
/// The `info!` line is the observable proof the limits reached kopia — the e2e
/// scenarios assert on it, and its ABSENCE is the version-skew signal for a new
/// controller driving an old mover image. Emitted only after kopia accepted
/// them, so it can never claim a throttle that is not in force. One line per
/// APPLICATION, not per run: a flow that opens several connections logs it once
/// per connection, which is what lets an e2e assert that every one of them was
/// capped. A first migrate seed opens three (the replica, the seed's local
/// client, the post-seed reconnect — its probe connect FAILS on the
/// uninitialized backend, which is what arms the seed, so it never reaches its
/// own application); a resuming one opens four, since that probe connect
/// succeeds.
///
/// Applied on read-only connections too. `repository throttle set` registers a
/// kopia *write* action, but is empirically accepted on a `--readonly` connect
/// against kopia 0.23.1 — pinned by
/// `crates/kopia/tests/integration_set_client_throttle.rs`, with `set-parameters`
/// as the control probe that does hard-error there. So no read-write flip is
/// needed anywhere, and `mode: ReadOnly` repositories are throttled like any
/// other.
pub(crate) async fn apply_repository_throttle(
    client: &DirectReadClient,
    throttle: &ThrottleSpec,
) -> Result<()> {
    repository_throttle_set(client, throttle)
        .await
        .map_err(|source| MoverError::Kopia {
            op: KopiaOp::ThrottleSet,
            source,
        })
}

/// [`apply_repository_throttle`] with the bare kopia error, for
/// [`connect_and_throttle`], whose [`ConnectFailure`] labels the op itself.
async fn repository_throttle_set(
    client: &DirectReadClient,
    throttle: &ThrottleSpec,
) -> std::result::Result<(), KopiaError> {
    if throttle.is_empty() {
        return Ok(());
    }
    client.repository_throttle_set(&throttle.to_kopia()).await?;
    info!(
        upload = ?throttle.upload_bytes_per_second,
        download = ?throttle.download_bytes_per_second,
        read_ops = ?throttle.read_ops_per_second,
        write_ops = ?throttle.write_ops_per_second,
        "applied repository throttle"
    );
    Ok(())
}

/// Directory under the writable kopia-cache `emptyDir` where the mover stages
/// file-based backend credentials (SFTP key/known_hosts, GCS JSON, rclone.conf).
/// Shares the cache mount so it is writable on the read-only-root mover pod.
pub(crate) fn credential_staging_dir() -> PathBuf {
    PathBuf::from(kopiur_kopia::env::DEFAULT_CACHE_DIR).join("creds")
}

/// What a run connects with, ready to use: everything kopia reads from a file is
/// written.
#[derive(Debug)]
pub(crate) enum PreparedConnect {
    /// The storage, with any file-based credentials staged.
    Direct(ConnectSpec),
    /// The kopia server, with any CA bundle written.
    Server(ServerConnectSpec),
}

impl PreparedConnect {
    /// The storage, for an operation that needs it.
    pub(crate) fn direct(&self, operation: &'static str) -> Result<&ConnectSpec> {
        match self {
            PreparedConnect::Direct(connect) => Ok(connect),
            PreparedConnect::Server(_) => {
                Err(ServerRunError::OperationNeedsStorage { operation }.into())
            }
        }
    }
}

/// Prepare this run's connect.
///
/// For storage, first materialize any file-based backend credentials
/// (SFTP/GCS/rclone) from the environment into files under
/// [`credential_staging_dir`]. Env-only backends (S3/Azure/B2/WebDAV) pass through
/// unchanged. For a kopia server, write its CA bundle, and refuse a throttle: the
/// user asked for a cap that nothing would apply.
pub(crate) fn prepare_connect(spec: &MoverWorkSpec) -> Result<PreparedConnect> {
    match &spec.repository {
        RepositoryConnect::Direct(direct) => {
            let mut connect = direct.to_connect_spec();
            credentials::materialize(&mut connect, &credential_staging_dir())?;
            Ok(PreparedConnect::Direct(connect))
        }
        RepositoryConnect::Server(server) => {
            if !spec.throttle.is_empty() {
                return Err(ServerRunError::SettingNeedsStorage {
                    setting: "throttle",
                }
                .into());
            }
            stage_ca_bundle(server, |key| std::env::var(key).ok())?;
            Ok(PreparedConnect::Server(server.as_ref().clone()))
        }
    }
}
