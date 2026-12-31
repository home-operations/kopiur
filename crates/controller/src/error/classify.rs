//! Secondary classifications of [`Error`]: what the apiserver answered, and
//! whether the failure is one of the client's transport rather than of the
//! request.

use super::Error;

impl Error {
    /// The HTTP status the apiserver answered with, when this error IS an
    /// apiserver answer ([`Error::Kube`] carrying a `Status`, or
    /// [`Error::ChildRejected`]). For call sites that branch on a code after
    /// an apply: matching `Error::Kube(kube::Error::Api(..))` alone would miss
    /// the 422s [`crate::io::apply`] now reports as `ChildRejected`.
    pub fn api_code(&self) -> Option<u16> {
        let kube = match self {
            Error::Kube(e) => e,
            Error::ChildRejected { source, .. } => source.as_ref(),
            Error::SnapshotCleanupBlocked { source, .. } => return source.api_code(),
            Error::Kopia(_)
            | Error::Validation(_)
            | Error::Route(_)
            | Error::RepositoryParked(_)
            | Error::ServerRepositoryRefused(_)
            | Error::MissingDependency(_)
            | Error::MissingCaBundle(_)
            | Error::BlockedOnGrant(_)
            | Error::MissingRecordedIdentity(_)
            | Error::MissingSourcePvc(_)
            | Error::InheritSourceMissing(_)
            | Error::Serialization(_)
            | Error::BuildJob(_)
            | Error::InvalidSchedule(_)
            | Error::Invariant(_)
            | Error::WebhookSetup(_)
            | Error::WebhookCert(_)
            | Error::CatalogExpiryIncomplete { .. } => return None,
        };
        kube_api_status(kube).map(|status| status.code)
    }

    /// Whether a failed apply of the SAME object may succeed on a plain retry:
    /// the apiserver lost a create race or is overloaded or failing (`409`,
    /// `429`, any `5xx`), or the client could not reach it at all.
    ///
    /// The verify queue (#892) keeps a cell's place only for these: any other
    /// failure will repeat on the next pass, and a cell that kept its place
    /// through it would be admitted first, fail, and be put back forever,
    /// with every other cell of the repository waiting behind it.
    /// Exhaustive `match` (ADR §5.5): a new variant cannot compile unclassified.
    pub fn apply_retry_may_succeed(&self) -> bool {
        match self {
            Error::Kube(e) => match kube_api_status(e) {
                Some(status) => matches!(status.code, 409 | 429 | 500..=599),
                None => kube_error_is_transport(e),
            },
            Error::SnapshotCleanupBlocked { source, .. } => source.apply_retry_may_succeed(),
            Error::ChildRejected { .. }
            | Error::Kopia(_)
            | Error::Validation(_)
            | Error::Route(_)
            | Error::RepositoryParked(_)
            | Error::ServerRepositoryRefused(_)
            | Error::MissingDependency(_)
            | Error::MissingCaBundle(_)
            | Error::BlockedOnGrant(_)
            | Error::MissingRecordedIdentity(_)
            | Error::MissingSourcePvc(_)
            | Error::InheritSourceMissing(_)
            | Error::Serialization(_)
            | Error::BuildJob(_)
            | Error::InvalidSchedule(_)
            | Error::Invariant(_)
            | Error::WebhookSetup(_)
            | Error::WebhookCert(_)
            | Error::CatalogExpiryIncomplete { .. } => false,
        }
    }

    /// Whether publishing a failure Event for this error is futile because the
    /// SAME kube client the Recorder rides cannot currently complete requests.
    ///
    /// During an apiserver outage every reconcile fails with a transport error
    /// at once; publishing a Warning about "the API server is unreachable" TO
    /// the unreachable API server only opens another doomed socket per failure
    /// (one of the fd-exhaustion amplifiers in the apiserver-outage incident).
    /// Everything that is NOT a kube transport failure keeps publishing — the
    /// Event is the user-visible breadcrumb, and for those the client works.
    /// Exhaustive `match` (ADR §5.5): a new variant cannot compile unclassified.
    pub fn event_publish_futile(&self) -> bool {
        match self {
            Error::Kube(e) => kube_error_is_transport(e),
            Error::SnapshotCleanupBlocked { source, .. } => source.event_publish_futile(),
            Error::Kopia(_)
            | Error::Validation(_)
            | Error::Route(_)
            | Error::RepositoryParked(_)
            | Error::ServerRepositoryRefused(_)
            | Error::MissingDependency(_)
            | Error::MissingCaBundle(_)
            | Error::BlockedOnGrant(_)
            | Error::MissingRecordedIdentity(_)
            | Error::MissingSourcePvc(_)
            | Error::InheritSourceMissing(_)
            | Error::Serialization(_)
            | Error::BuildJob(_)
            | Error::InvalidSchedule(_)
            | Error::Invariant(_)
            | Error::WebhookSetup(_)
            | Error::WebhookCert(_)
            | Error::CatalogExpiryIncomplete { .. }
            | Error::ChildRejected { .. } => false,
        }
    }

    /// `(reason, message)` for a condition, when this error says that a repository
    /// cannot be used as it is stored, or not by this object. An edit fixes it and
    /// nothing else does, so whoever refers to the repository has to say so on its own
    /// status. Everything else has its own reporting.
    pub fn repository_unusable(&self) -> Option<(&'static str, String)> {
        use crate::consts::{KOPIA_SERVER_REFUSED_REASON, REPOSITORY_ACCESS_INVALID_REASON};
        match self {
            Error::Route(_) | Error::RepositoryParked(_) => Some((
                REPOSITORY_ACCESS_INVALID_REASON,
                format!("the repository cannot be used: {self}"),
            )),
            Error::ServerRepositoryRefused(_) => {
                Some((KOPIA_SERVER_REFUSED_REASON, self.to_string()))
            }
            Error::SnapshotCleanupBlocked { source, .. } => source
                .repository_unusable()
                .map(|(reason, _)| (reason, self.to_string())),
            Error::Kube(_)
            | Error::Kopia(_)
            | Error::Validation(_)
            | Error::MissingDependency(_)
            | Error::MissingCaBundle(_)
            | Error::BlockedOnGrant(_)
            | Error::MissingRecordedIdentity(_)
            | Error::MissingSourcePvc(_)
            | Error::InheritSourceMissing(_)
            | Error::Serialization(_)
            | Error::BuildJob(_)
            | Error::InvalidSchedule(_)
            | Error::Invariant(_)
            | Error::WebhookSetup(_)
            | Error::WebhookCert(_)
            | Error::CatalogExpiryIncomplete { .. }
            | Error::ChildRejected { .. } => None,
        }
    }
}

/// Transport/client-infrastructure failures, where an Event POST would ride
/// the same broken path the failing call just used. Exhaustive over the
/// `kube::Error` variants compiled under this workspace's kube features
/// (`client`, `rustls-tls`, `ws`) — `kube::Error` is not `#[non_exhaustive]`,
/// so a kube bump that adds a variant forces a classification decision here
/// instead of silently defaulting.
fn kube_error_is_transport(err: &kube::Error) -> bool {
    match err {
        // Futile: the client cannot complete ANY request right now — a dead or
        // unreachable endpoint (`Service` is the incident's
        // "ServiceError: client error (Connect)"), a connection that died
        // mid-stream, an unusable TLS/auth/config layer.
        kube::Error::Service(_)
        | kube::Error::HyperError(_)
        | kube::Error::ReadEvents(_)
        | kube::Error::RustlsTls(_)
        | kube::Error::TlsRequired
        | kube::Error::Auth(_)
        | kube::Error::InferConfig(_)
        | kube::Error::InferKubeconfig(_)
        | kube::Error::ProxyProtocolUnsupported { .. }
        | kube::Error::ProxyProtocolDisabled { .. } => true,
        // Publishable: the apiserver ANSWERED (`Api` — any code, including a
        // 429/500/503 from a half-alive control plane) or the failure is local
        // to THIS request's payload/URL — the transport itself works, so the
        // Warning Event both can and should reach the user.
        kube::Error::Api(_)
        | kube::Error::FromUtf8(_)
        | kube::Error::LinesCodecMaxLineLengthExceeded
        | kube::Error::HttpError(_)
        | kube::Error::SerdeError(_)
        | kube::Error::BuildRequest(_)
        | kube::Error::Discovery(_)
        | kube::Error::UpgradeConnection(_) => false,
    }
}

/// The apiserver's `Status` answer inside a `kube::Error`, or `None` when the
/// error is not an apiserver answer. Exhaustive for the same reason as
/// [`kube_error_is_transport`]: `kube::Error` is not `#[non_exhaustive]`, so a
/// kube bump that adds a variant must be placed here.
pub(crate) fn kube_api_status(err: &kube::Error) -> Option<&kube::core::Status> {
    match err {
        kube::Error::Api(status) => Some(status),
        kube::Error::Service(_)
        | kube::Error::HyperError(_)
        | kube::Error::ReadEvents(_)
        | kube::Error::RustlsTls(_)
        | kube::Error::TlsRequired
        | kube::Error::Auth(_)
        | kube::Error::InferConfig(_)
        | kube::Error::InferKubeconfig(_)
        | kube::Error::ProxyProtocolUnsupported { .. }
        | kube::Error::ProxyProtocolDisabled { .. }
        | kube::Error::FromUtf8(_)
        | kube::Error::LinesCodecMaxLineLengthExceeded
        | kube::Error::HttpError(_)
        | kube::Error::SerdeError(_)
        | kube::Error::BuildRequest(_)
        | kube::Error::Discovery(_)
        | kube::Error::UpgradeConnection(_) => None,
    }
}
