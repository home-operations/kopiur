//! Credential projection, the Helm feature flags that grant its RBAC, and the
//! namespace opt-in hints for privileged / stream-exec movers.

// Sibling constants, in scope for intra-doc links only.
#[cfg(doc)]
use super::*;

/// `reason` for [`CREDENTIALS_AVAILABLE_CONDITION`] = `True` when the operator
/// supplied the credential Secret(s) itself via projection (opt-in
/// `spec.credentialProjection`), rather than the user pre-creating them.
pub const CREDENTIALS_PROJECTED_REASON: &str = "Projected";
/// Annotation stamped on a projected credential Secret recording its source
/// (`<namespace>/<name>`), so an operator can see a copy is kopiur-managed and
/// where it came from. Paired with the `app.kubernetes.io/managed-by=kopiur` +
/// `app.kubernetes.io/component=credentials` labels.
pub const PROJECTED_FROM_ANNOTATION: &str = "kopiur.home-operations.com/projected-from";
/// Label marking a projected credential Secret as a **stable per-CR** copy
/// (value [`CREDS_SCOPE_CR`]), i.e. named `{cr-prefix}-creds-{idx}` and
/// refreshed in place on every run. Its ABSENCE on a Secret that carries
/// [`PROJECTED_FROM_ANNOTATION`] identifies a legacy per-run copy (pre-#231
/// operator versions named copies after per-slot mover Jobs, accumulating one
/// per run forever) — exactly what the periodic sweep reaps.
pub const CREDS_SCOPE_LABEL: &str = "kopiur.home-operations.com/creds-scope";
/// The `app.kubernetes.io/component` value on projected credential Secrets.
pub const CREDS_COMPONENT: &str = "credentials";
/// The [`CREDS_SCOPE_LABEL`] value for stable per-CR projected copies.
pub const CREDS_SCOPE_CR: &str = "cr";
/// Annotation stamped with the RFC 3339 instant of the projection that wrote a
/// credential copy. It has two jobs, and both are load-bearing for the sweep:
///
/// 1. **It makes the re-projection a real write.** A stable copy is refreshed in
///    place by a force server-side apply, and an SSA that yields a byte-identical
///    object is a no-op at the apiserver — no write, and crucially *no
///    `resourceVersion` bump*. Every sweep delete is pinned to the
///    `resourceVersion` the sweep classified, so without a moving field a run that
///    re-projects between the sweep's LIST and its DELETE would NOT invalidate the
///    precondition, and the sweep would delete a Secret a live Job is about to read
///    (`CreateContainerConfigError`). A fresh timestamp per projection guarantees
///    the RV moves, so that delete 409s and the copy is spared.
/// 2. **It is the copy's real age.** `creationTimestamp` never resets on an object
///    refreshed in place, so it cannot answer "has any run touched this lately?".
///    This can. Absent (every copy written before this annotation existed), callers
///    fall back to `creationTimestamp`.
pub const PROJECTED_AT_ANNOTATION: &str = "kopiur.home-operations.com/projected-at";

/// Helm value (chart `values.yaml`) that grants the operator `secrets` create/patch
/// so credential projection (`spec.credentialProjection`) works. Surfaced verbatim in
/// the actionable 403 error when a projection write is forbidden, so the message and
/// the chart never drift. See `deploy/helm/kopiur/templates/{role,clusterrole}.tpl`.
pub const CREDENTIAL_PROJECTION_FLAG: &str = "features.credentialProjection.enabled";
/// Helm value that grants the operator `secrets` create/patch/delete so the kopia
/// web-UI server (`spec.server`) works (generated-auth Secret + cross-namespace
/// credentials mirror + teardown delete). Surfaced verbatim in the actionable 403
/// error when a server Secret write is forbidden.
pub const KOPIA_UI_FLAG: &str = "features.kopiaUi.enabled";

/// Event `action` (remediation hint) for a refused privileged mover.
pub const ALLOW_PRIVILEGED_MOVER_ACTION: &str = "AnnotateNamespaceForPrivilegedMovers";

/// Event `action` (remediation hint) for a refused stream-source mover.
pub const ALLOW_STREAM_EXEC_ACTION: &str = "AnnotateNamespaceForStreamExec";
