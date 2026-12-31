//! Single source of truth for every e2e name, fixture value, and env-knob.
//!
//! Honors the project's centralize-env-and-config rule: the harness, the Rust
//! `World`/fixtures, and the test bodies all read these constants instead of
//! re-typing literals. The mise infra tasks own the host-level mirror of these
//! values (cluster name, hostPath layout); where a value crosses that boundary
//! it is documented here so the two stay in lockstep.

/// Namespace the chart-installed operator runs in. The mise `e2e-helm` task
/// installs `--namespace` here (`with` `--create-namespace`).
pub const OPERATOR_NS: &str = "kopiur-e2e";

/// Workload namespace for the cross-namespace scenarios (a Snapshot/bootstrap in a
/// namespace separate from the operator's). Provisioned by `World` (`Need::WorkloadNs`).
pub const WORKLOAD_NS: &str = "kopiur-e2e-xns";

/// The docker container backing the kind cluster's (single) control-plane
/// node: `<cluster>-control-plane`. Crosses the host boundary — the cluster
/// name is `CLUSTER=kopiur-e2e` in `crates/e2e/mise.toml` (`cluster-create`);
/// keep the two in lockstep. Used by the apiserver-flap resilience scenario
/// to kill the kube-apiserver static pod's process from the host.
pub const KIND_CONTROL_PLANE_CONTAINER: &str = "kopiur-e2e-control-plane";

/// Workload namespace for the credential-projection scenarios. Like [`WORKLOAD_NS`]
/// it has a source PVC, but DELIBERATELY no credentials Secret — so a mover there
/// fails without projection and succeeds with it. Provisioned by `Need::ProjectionNs`.
pub const PROJECTION_NS: &str = "kopiur-e2e-proj";

mod backends;
mod kopia_server;
mod minio;
mod secrets;
mod volumes;

pub use backends::*;
pub use kopia_server::*;
pub use minio::*;
pub use secrets::*;
pub use volumes::*;

// --- web console (kopiur-ui) roles and bindings ---------------------------------
/// The aggregate human ClusterRole the chart renders (`ui.rbac.userRoles`). Bound
/// cluster-wide, because the console is a fleet view.
pub const UI_USER_ROLE: &str = "kopiur-ui-user";
/// The e2e's ClusterRoleBinding of [`UI_USER_ROLE`] to the permitted subject.
pub const UI_USER_BINDING: &str = "kopiur-e2e-ui-user";
/// The in-snapshot file-browser ClusterRole (`ui.rbac.browseRole`). Deliberately
/// NOT aggregated into [`UI_USER_ROLE`], and bound only by namespaced RoleBinding:
/// granting it in a namespace grants that namespace's repository credentials.
pub const UI_BROWSE_ROLE: &str = "kopiur-ui-browse";
/// The e2e's namespaced RoleBinding of [`UI_BROWSE_ROLE`] to the permitted subject.
pub const UI_BROWSE_BINDING: &str = "kopiur-e2e-ui-browse";

// --- Repository throttle (#374) ------------------------------------------------
/// The mover's log line proving `moverDefaults.throttle` reached kopia on a
/// connection (`crates/mover/src/flow/connect.rs::apply_repository_throttle`). Scenarios
/// assert on THIS, not on timing: kopia's limits only bite cold-cache backend
/// traffic, so a generous cap changes no runtime and a timing-based assertion
/// would be a silent green. Keep in lockstep with the mover's `info!` message.
pub const THROTTLE_APPLIED_LOG: &str = "applied repository throttle";

/// A deliberately NON-BINDING throttle (100 MiB/s) for the scenarios that assert
/// the throttle is applied at all. Generous on purpose: it must not move any
/// scenario's runtime, and a low byte cap is punishing out of all proportion on
/// the small-object workloads these fixtures produce.
pub const THROTTLE_BYTES_PER_SECOND: i64 = 104_857_600;

// --- foreign-repo seeder (tests/import/) --------------------------------------
/// The locally-built mover image (loaded into kind by `images-load`). The import
/// e2e re-uses it to run RAW `kopia` against MinIO — creating a repository and
/// snapshots OUTSIDE kopiur, under foreign identities — because it ships the
/// exact kopia binary the operator runs (and the image is already in the node,
/// so no extra pull). Distroless: every kopia invocation is one exec-style
/// (init)container, no shell.
pub const MOVER_IMAGE: &str = "kopiur/mover:e2e";
/// Path of the kopia binary inside [`MOVER_IMAGE`] (see docker/Dockerfile.mover).
pub const KOPIA_BIN: &str = "/usr/local/bin/kopia";

// --- slow-mover fixture (crates/e2e/src/slow_mover.rs) --------------------------
/// The e2e-only SLOW mover image: [`MOVER_IMAGE`] with a busybox entrypoint that
/// sleeps before exec'ing the real mover, so a mover Job holds its concurrency
/// slot for a deterministic window (docker/Dockerfile.mover-slow). Built and
/// kind-loaded by the `image-mover-slow`/`images-load` tasks in
/// `crates/e2e/mise.toml`; a hermetic test in this module asserts that lockstep.
///
/// Swapped in at runtime by [`crate::slow_mover`], never by the chart.
pub const SLOW_MOVER_IMAGE: &str = "kopiur/mover-slow:e2e";

/// The mover image reference EXACTLY as the chart renders it into
/// `KOPIUR_MOVER_IMAGE` (`deploy/e2e/values.yaml`, `mover.image`).
///
/// Same image as [`MOVER_IMAGE`] — containerd normalizes `kopiur/mover:e2e` to
/// `docker.io/kopiur/mover:e2e` — but restoring the fixture writes THIS spelling
/// so the Deployment goes back byte-identical to its installed state, leaving no
/// phantom drift for a `helm diff`, a re-`helm upgrade`, or an assertion that
/// reads the env value. A hermetic test keeps it in lockstep with the values file.
pub const CHART_MOVER_IMAGE: &str = "docker.io/kopiur/mover:e2e";

// --- operator Deployment (the chart's controller workload) ----------------------
/// The operator controller `Deployment` the chart installs (`<release>-controller`,
/// release `kopiur`) in [`OPERATOR_NS`]. Patch target for the scenarios that
/// reshape the running operator (mover image, env knobs); always restore it.
pub const CONTROLLER_DEPLOYMENT: &str = "kopiur-controller";
/// The controller container's name inside [`CONTROLLER_DEPLOYMENT`]
/// (`deploy/helm/kopiur/templates/deployment.tpl`) — the strategic-merge key for
/// container-scoped patches.
pub const CONTROLLER_CONTAINER: &str = "controller";
/// Controller env naming the image used for mover Jobs
/// (`crates::controller::config::MOVER_IMAGE_ENV`). Mirrored here as a DELIBERATE
/// literal: the e2e crate does not depend on the controller crate, and this is a
/// wire contract the harness writes — a rename must fail the e2e run loudly.
pub const MOVER_IMAGE_ENV: &str = "KOPIUR_MOVER_IMAGE";

// --- identity / apply ----------------------------------------------------------
/// Distroless-nonroot uid the controller AND mover Jobs share so a hostPath repo
/// (written 0700 by kopia) is accessible to both.
pub const MOVER_UID: i64 = 65532;
/// Server-side-apply field manager for objects the e2e harness owns.
pub const FIELD_MANAGER: &str = "kopiur-e2e";

#[cfg(test)]
mod tests;
