//! The problem responses the browse plane answers with when a session or a
//! listing cannot be served.

use std::time::Duration;

use kopiur_ops::error::OpsError;

use crate::api::problem::{ApiError, problem};
use crate::auth::redact::redact_text;

/// The 409 (or 404) that says a browse session has to be started first.
///
/// One function for both statuses so the `type` URN, the explanation, and the
/// remediation cannot drift between "you asked whether there is one" and "you
/// tried to use one".
pub(super) fn no_session(status: u16, namespace: &str, name: &str) -> ApiError {
    problem(
        status,
        "session-required",
        format!("No browse session is running for {namespace}/{name}."),
        "Reading a snapshot's files needs a running session pod.",
        "start a browse session first (the \"start session\" button, or POST to this \
         snapshot's /session endpoint)",
    )
}

/// A readiness wait that ran out of budget.
pub(super) fn session_ready_timeout(budget: Duration) -> ApiError {
    problem(
        504,
        "timeout",
        format!(
            "The browse session pod was not ready within {}s.",
            budget.as_secs()
        ),
        "The pod may still be pulling its image or connecting to the repository.",
        "retry in a moment. If it never becomes ready, check the kopiur-browse-* pod's events \
         and logs, or raise KOPIUR_UI_SESSION_READY_TIMEOUT",
    )
}

/// Turn an ops failure into an API error, redacting pod-authored text first.
///
/// Two `OpsError` variants carry text written by the session pod rather than by
/// kopiur, and both reach the browser verbatim through the plain `From` impl:
///
/// * [`OpsError::SessionPodFailed`] — the last lines of a failed session pod's
///   log. Exactly the diagnostic a user needs, and exactly where a mover that
///   logged its environment would put credentials.
/// * [`OpsError::SessionExec`] — kopia's stderr from a failed `kopia show`.
///   Usually mundane ("unable to open object"), but it is the *pod's* stderr and
///   nothing constrains what a future kopia, or a wrapper, prints there.
///
/// [`redact_text`] masks the values of `AWS_`/`KEY`-shaped tokens and leaves the
/// rest, so the message stays useful; running it over both is free and removes
/// the need to reason about which one is safe today.
///
/// The `match` is over exactly these two so a third pod-authored payload has to
/// be added deliberately.
pub(super) fn session_error(error: OpsError) -> ApiError {
    match error {
        OpsError::SessionPodFailed {
            job,
            namespace,
            detail,
        } => ApiError::from(OpsError::SessionPodFailed {
            job,
            namespace,
            detail: redact_text(&detail),
        }),
        OpsError::SessionExec { what, stderr } => ApiError::from(OpsError::SessionExec {
            what,
            stderr: redact_text(&stderr),
        }),
        other => ApiError::from(other),
    }
}

/// **Pure.** Turn a *directory* read's failure into an API error, naming the cap
/// when that is what was hit.
///
/// `exceeded` rather than a `&CappedAccess` so this is a plain function over
/// plain data: a `CappedAccess` owns an `ExecSession`, which has no public
/// constructor, so a version taking one could never be unit-tested — and the
/// status, the URN and the remediation are precisely what a test needs to pin.
pub fn listing_error(error: OpsError, exceeded: bool, cap: u64, path: &str) -> ApiError {
    if !exceeded {
        return session_error(error);
    }
    problem(
        422,
        "directory-too-large",
        format!(
            "The listing for {:?} is larger than this deployment will buffer ({cap} bytes).",
            if path.is_empty() { "/" } else { path },
        ),
        "The UI buffers a whole directory listing in memory.",
        "list it with `kubectl kopiur ls`, or raise KOPIUR_UI_MAX_MANIFEST_BYTES",
    )
}

/// **Pure.** Turn the *snapshot catalog* read's failure into an API error.
///
/// A separate problem from [`listing_error`] because it has a separate cause and
/// a separate remedy. Resolving a snapshot's root runs `kopia snapshot list
/// --all`, whose size is the number of snapshots in the **repository** — every
/// identity, every schedule, all of history. When that is what overflowed, the
/// user is not browsing a huge directory and `kubectl kopiur ls` will hit the
/// same wall; the answer is repository retention (or a bigger buffer), so
/// telling them to run `ls` would be sending them in a circle.
pub fn catalog_error(error: OpsError, exceeded: bool, cap: u64) -> ApiError {
    if !exceeded {
        return session_error(error);
    }
    problem(
        422,
        "catalog-too-large",
        format!(
            "This repository's snapshot catalog is larger than this deployment will buffer \
             ({cap} bytes)."
        ),
        "Browsing starts by reading the repository's whole snapshot list, which is too big.",
        "reduce the snapshot count (tighten retention and run maintenance), or raise \
         KOPIUR_UI_MAX_MANIFEST_BYTES; `kubectl kopiur ls` will not work around this",
    )
}
