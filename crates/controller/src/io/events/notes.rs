//! Composing Event notes: the 1024-byte note cap, kopia-error framing removal,
//! and the per-class backend-failure remediation notes.

use kopiur_api::Diagnostic;
use kopiur_api::recorded::truncate_utf8;
use kopiur_kopia::KopiaErrorClass;

use crate::consts::{CHECK_BACKEND_ACTION, CHECK_CREDENTIALS_ACTION, CHECK_PERMISSIONS_ACTION};

/// Kubernetes caps an Event's `note` at 1024 bytes (the apiserver validates with
/// Go's `len`, i.e. bytes). A longer note is rejected with a 422, so the
/// *actionable* warning never reaches `kubectl describe`. We clamp every
/// composed note to this.
pub(crate) const EVENT_NOTE_MAX_BYTES: usize = 1024;

/// Budget for the kopia error message embedded *inside* a note. Capping the
/// message before composing keeps the surrounding remediation text — the part a
/// user actually acts on — from being eaten by a huge kopia stderr tail when the
/// whole note is finally clamped to [`EVENT_NOTE_MAX_BYTES`].
pub(super) const EVENT_MESSAGE_BUDGET_BYTES: usize = 512;

/// Appended to a string that was truncated, signalling the cut to readers.
pub(crate) const TRUNCATION_MARKER: &str = "…";

/// Peel the `… failed (…): ` framing that a [`KopiaError`](kopiur_kopia::KopiaError)
/// / `MoverError` `Display` wraps the real error in, down to the innermost human
/// detail — so an Event note that *already* names the backend failure and its
/// class reads as one sentence, not a nested one.
///
/// A bootstrap failure **nests** the two: the mover's `MoverError` frames a
/// `KopiaError`, giving
/// `<op> failed (class X): kopia `…` failed (exit code N, class X): <detail>`.
/// Both layers are peeled. A bare stderr fragment (no such framing) is returned
/// unchanged.
/// A `kube::Error::Api` `Display` appends a full ` (Status { … })` Debug dump of
/// the response — noise in an operator note. Keep the human `ApiError: <msg>:
/// <reason>` head and drop the debug tail.
pub(super) fn kube_error_brief(message: &str) -> &str {
    match message.find(" (Status {") {
        Some(i) => &message[..i],
        None => message,
    }
}

pub(super) fn kopia_detail(message: &str) -> &str {
    let mut msg = message;
    // Peel one `… failed (…): ` layer at a time. The `"failed ("` guard on the
    // text before each `"): "` boundary means we only strip real error framing,
    // never a `"): "` that merely appears inside the innermost detail.
    while let Some(boundary) = msg.find("): ") {
        if !msg[..boundary].contains("failed (") {
            break;
        }
        msg = &msg[boundary + "): ".len()..];
    }
    msg
}

/// Truncate `s` to at most `max` bytes on a UTF-8 char boundary, appending
/// [`TRUNCATION_MARKER`] when anything was dropped. The result is always
/// `<= max` bytes (assuming `max >= TRUNCATION_MARKER.len()`).
pub(crate) fn truncate_for_note(s: &str, max: usize) -> String {
    if s.len() <= max {
        return s.to_string();
    }
    let kept = truncate_utf8(s, max.saturating_sub(TRUNCATION_MARKER.len()));
    format!("{kept}{TRUNCATION_MARKER}")
}

/// Map a kopia failure class to the `(action, note)` of the Warning Event we
/// surface on the repository CR. The Event `reason` is the class label itself
/// (`class.as_str()`, set by the caller) so it matches the `Bootstrapped=False`
/// condition reason and is machine-readable; only the remediation hint and the
/// human note vary here. Exhaustive on `KopiaErrorClass` so a new class forces an
/// explicit decision (ADR §5.5).
///
/// The kopia `message` (which carries the stderr tail, up to ~4 KB) is truncated
/// to [`EVENT_MESSAGE_BUDGET_BYTES`] before composing and the whole note is
/// clamped to [`EVENT_NOTE_MAX_BYTES`], so the Event always publishes and the
/// remediation hint always survives.
///
/// `uid` is the operator's effective UID (from [`operator_uid`]) — reported
/// verbatim in the `PermissionDenied` hint so the `chown` advice names the real
/// UID the operator runs as, not a hardcoded guess (it varies with the chart's
/// `podSecurityContext.runAsUser`).
pub(crate) fn backend_failure_event(
    class: KopiaErrorClass,
    message: &str,
    uid: u32,
) -> (&'static str, String) {
    // The detail is the kopia specifics (already humanized by `KopiaError`'s
    // Display); strip its redundant framing and cap it so the remediation hint is
    // never eaten when the whole note is finally clamped.
    let detail = truncate_for_note(kopia_detail(message), EVENT_MESSAGE_BUDGET_BYTES);
    // Each arm leads with the specific problem, states the kopia detail as the
    // `because`, and ends with the concrete fix. Split per class (no OR catch-all)
    // so a new `KopiaErrorClass` forces its own decision (ADR §5.5).
    let (action, note) = match class {
        KopiaErrorClass::AccessDenied => (
            CHECK_CREDENTIALS_ACTION,
            Diagnostic::new("the storage backend denied access")
                .because(detail)
                .fix(
                    "check the credentials Secret, and that the bucket/container/path exists \
                     (some backends report a missing bucket as \"Access Denied\")",
                )
                .to_string(),
        ),
        KopiaErrorClass::PermissionDenied => (
            CHECK_PERMISSIONS_ACTION,
            Diagnostic::new("the repository path is not writable by the operator")
                .because(detail)
                .fix(format!(
                    "make the export or PVC writable by UID {uid} (e.g. `chown -R {uid} <path>`)"
                ))
                .to_string(),
        ),
        KopiaErrorClass::AuthFailure => (
            CHECK_CREDENTIALS_ACTION,
            Diagnostic::new("the repository password was rejected")
                .because(detail)
                .fix("check the `KOPIA_PASSWORD` key in the repository's password Secret")
                .to_string(),
        ),
        KopiaErrorClass::RepositoryUnavailable => (
            CHECK_BACKEND_ACTION,
            Diagnostic::new("the repository backend is unreachable")
                .because(detail)
                .fix("check the endpoint, network and credentials; kopiur retries automatically")
                .to_string(),
        ),
        KopiaErrorClass::NotFound => (
            CHECK_BACKEND_ACTION,
            Diagnostic::new("the requested repository, snapshot, or path was not found")
                .because(detail)
                .fix(
                    "check the backend path/prefix; to create a new repository on an empty \
                     backend, set spec.create.enabled: true",
                )
                .to_string(),
        ),
        KopiaErrorClass::Locked => (
            CHECK_BACKEND_ACTION,
            Diagnostic::new("a repository lock is held by another writer")
                .because(detail)
                .fix("this usually clears on its own; kopiur retries automatically")
                .to_string(),
        ),
        KopiaErrorClass::SourceError => (
            CHECK_BACKEND_ACTION,
            Diagnostic::new("a source filesystem error occurred during upload")
                .because(detail)
                .fix("check the source volume and the mover pod logs; the run retries")
                .to_string(),
        ),
        KopiaErrorClass::ServerAccessDenied => (
            CHECK_CREDENTIALS_ACTION,
            Diagnostic::new("the kopia server denied access")
                .because(detail)
                .fix(
                    "check the login's username, hostname and password Secret, and that the \
                     server's access rules allow both snapshots and policies for this identity",
                )
                .to_string(),
        ),
        KopiaErrorClass::ServerCertificateUntrusted => (
            CHECK_BACKEND_ACTION,
            Diagnostic::new("the kopia server's certificate is not trusted")
                .because(detail)
                .fix(
                    "pin the fingerprint of the certificate the server serves now, or trust \
                     the CA that signed it for this host name",
                )
                .to_string(),
        ),
        KopiaErrorClass::UnsupportedOnServer => (
            CHECK_BACKEND_ACTION,
            Diagnostic::new("a kopia server does not offer this operation")
                .because(detail)
                .fix("run it where the repository's storage is connected directly")
                .to_string(),
        ),
        KopiaErrorClass::Unknown => (
            CHECK_BACKEND_ACTION,
            Diagnostic::new("the repository backend returned an unexpected error")
                .because(detail)
                .fix("see the mover pod logs and status.failure")
                .to_string(),
        ),
    };
    (action, truncate_for_note(&note, EVENT_NOTE_MAX_BYTES))
}

/// The Warning note for #258: a repository is `Ready` but its epoch/blob-retention
/// parameters (`spec.parameters`) were not applied, so `status.parameters`
/// silently disagrees with `spec`. Previously the note was the raw apply error
/// with no framing; now the raw error goes to the operator log (the caller logs
/// it) and this note carries the actionable what/why/fix. `err` is the apply
/// error's detail, embedded as the `because` (framing-stripped + capped).
pub(crate) fn epoch_parameters_not_applied_note(err: &str) -> String {
    let detail = truncate_for_note(kopia_detail(err), EVENT_MESSAGE_BUDGET_BYTES);
    let note = Diagnostic::new("spec.parameters could not be applied to the repository")
        .because(detail)
        .fix("check the operator log for the error, then re-apply spec.parameters")
        .to_string();
    truncate_for_note(&note, EVENT_NOTE_MAX_BYTES)
}

/// The operator's effective UID — the identity that writes a filesystem repo in
/// the controller's in-process kopia ops, and (by default) the mover pods' UID.
/// Surfaced in the `PermissionDenied` remediation hint so it names the real UID
/// rather than a hardcoded constant.
pub(crate) fn operator_uid() -> u32 {
    // SAFETY: geteuid() is always-succeeds and thread-safe; it has no
    // preconditions and cannot fail.
    unsafe { libc::geteuid() }
}
