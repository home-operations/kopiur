//! The per-kind inputs ([`SeedContext`]) and the arming outcome types
//! ([`SeedArming`], [`SeedPark`], [`ArmedSeed`]).

use k8s_openapi::api::core::v1::EnvVar;

use kopiur_api::backend::Backend;
use kopiur_api::common::RepositoryKind;
use kopiur_api::seed::SeedMode;
use kopiur_mover::jobs::VolumeMountSpec;
use kopiur_mover::workspec::SeedOpSpec;

use crate::io::ResolvedRepository;
use crate::jobs::CredsEnvFrom;

/// The three namespaces (plus the owner) that are all a repository kind has to
/// supply for the seeding machinery to work on either kind.
pub(crate) struct SeedContext<'a> {
    /// Namespace the bootstrap Job runs in — where projected copies land and
    /// where every `envFrom` Secret must resolve.
    pub job_ns: &'a str,
    /// Namespace a `kind: Repository` seed reference with no explicit
    /// `namespace` resolves in: the repository's own for a namespaced
    /// `Repository`, the operator's for a cluster-scoped `ClusterRepository`
    /// (which has none) — the same rule its credential `secretRef`s follow.
    pub source_default_ns: &'a str,
    /// Referrer namespace for resolving a BLOB seed backend's
    /// `tls.caBundleRef` ConfigMap: `Some(namespace)` for a namespaced
    /// `Repository`, `None` for a `ClusterRepository` (which selects the
    /// operator-namespace arm of `io::resolve_backend_ca`).
    pub ca_referrer_ns: Option<&'a str>,
    /// The repository CR's own name (names the projected-Secret prefix and the
    /// park messages).
    pub name: &'a str,
    /// The repository CR's owner reference — carried by any projected copy, so
    /// GC reaps it with the repository.
    pub owner: k8s_openapi::apimachinery::pkg::apis::meta::v1::OwnerReference,
    /// Which repository kind is being seeded — the co-resident-Secret rule
    /// differs (a `ClusterRepository`'s seed Secret must pin NO namespace),
    /// and it labels the defensive re-validation's messages.
    pub kind: RepositoryKind,
    /// This repository's own backend, for the defensive re-validation (the
    /// bare-path and mount-collision rules compare the two sides).
    pub repo_backend: &'a Backend,
    /// This repository's access mode — `spec.seed` on a `ReadOnly` repository
    /// is refused (the seed could never complete).
    pub repo_mode: kopiur_api::common::RepositoryMode,
    /// This repository's `spec.create`, for the inert-format-knob rule.
    pub repo_create: Option<&'a kopiur_api::common::CreateBehavior>,
}

/// What the seed-arming pass decided.
///
/// Closed enum + exhaustive `match` at the two call sites: "launch a seeding
/// Job", "park and re-check", and "there is no seed" are three genuinely
/// different reconcile outcomes, and a fourth cannot be added without both
/// reconcilers answering for it.
pub(crate) enum SeedArming {
    /// No seed is armed — build the bootstrap exactly as before #380.
    NotArmed,
    /// The seed cannot run: write `Seeded=False` from this park's gate row with
    /// its message, then re-check. Nothing is launched.
    Park(SeedPark),
    /// Everything resolved: launch a seeding bootstrap Job with this payload.
    Armed(Box<ArmedSeed>),
}

/// A refusal to launch a seed, as a condition to write.
///
/// The gate row rides the decision rather than being fixed at the writer,
/// because the park arms do NOT share a reason: most of them mean "the source
/// is not usable yet" (`WaitingForSeedSource`), while a workload-identity
/// conflict between the two backends is a different problem with a different
/// fix. Carrying the row keeps the condition written FROM the registry
/// (`io::upsert_gate`), so the triple the CLI's doctor matches and the one
/// stamped here cannot drift.
pub(crate) struct SeedPark {
    /// The registry row this park's condition is written from.
    pub gate: &'static kopiur_api::gates::StructuralGate,
    /// The actionable park message (what is blocked / why / how to fix).
    pub message: String,
}

impl SeedPark {
    /// A park on the "the seed source is not usable (yet)" gate — the arms an
    /// operator fixes by changing the SOURCE side or the reference to it.
    pub(super) fn source_not_usable(message: String) -> Self {
        Self {
            gate: &kopiur_api::gates::SEED_SOURCE_NOT_READY_GATE,
            message,
        }
    }
}

/// A fully-resolved seed, ready to ride a bootstrap Job.
pub(crate) struct ArmedSeed {
    /// The mover payload (`BootstrapRepositoryOp::seed`).
    pub op: SeedOpSpec,
    /// Which copy mechanism this is — for the marker, the metric and the logs.
    pub mode: SeedMode,
    /// `SeedSource::describe()`, the ONE rendering of the source that reaches
    /// `status.seed.source`, the mover's outcome and the Event.
    pub source_description: String,
    /// EXTRA `envFrom` entries for the seed source, all under
    /// `KOPIUR_SEED_` so its keys cannot collide with this repository's
    /// identically-named ambient ones.
    pub creds: Vec<CredsEnvFrom>,
    /// `KOPIUR_SEED_KOPIA_PASSWORD` (migrate mode only — a blob mirror shares
    /// this repository's own password by construction).
    pub extra_env: Vec<EnvVar>,
    /// A filesystem seed source's volume, carried in the Job builder's spare
    /// `source_volume` slot (the bootstrap's own `repo_volume` slot is taken).
    /// Admission guarantees the two mount paths differ.
    pub source_volume: Option<VolumeMountSpec>,
    /// The seed source's backend, so the Job's run identity is resolved against
    /// BOTH backends — one pod touches two of them, and a workload identity on
    /// either names the ServiceAccount the pod runs as.
    pub source_backend: Backend,
    /// How many source Secrets were projected cross-namespace this pass (for
    /// `kopiur_secrets_projected`).
    pub projected: u64,
}

/// The migrate-mode seed source, resolved. Kept as a struct so [`seed_op_for`](super::plan::seed_op_for)
/// stays pure and testable without a cluster.
pub(crate) struct SeedSourceRepository<'a> {
    /// The source's kind (drives the wire `kind` string).
    pub kind: RepositoryKind,
    /// The source CR's name.
    pub name: &'a str,
    /// The source's resolved backend/encryption/CA surface — and its
    /// `moverDefaults`, which is where the REPLICA side's throttle comes from
    /// (kopia's limits are per connection, so the replica's cap can only be the
    /// replica's own default, never the seeded repository's).
    pub repo: &'a ResolvedRepository,
}
