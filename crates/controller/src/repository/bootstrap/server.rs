//! What a bootstrap pass decides differently for a repository behind a kopia server:
//! when it has to connect again, what it may ask for, and which `status.uniqueId`
//! follows. Direct storage keeps the answers it always had. Pure.

use kopiur_api::common::{CreateBehavior, MoverDefaults};
use kopiur_api::repository::{
    AnyRepository, ObservedRepositoryId, RepositoryParameters, RepositoryRoute,
};
use kopiur_api::validate::server_url_change_acknowledged;

use super::attempt::differ;
use crate::repository::shared::RepoObject;

/// Whether a repository has to connect again although nothing scheduled asks for it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum FreshConnect {
    /// What `status` records is what a connect would use now.
    NotNeeded,
    /// `status.uniqueId` names another server than the spec. The change was
    /// acknowledged, or the repository would be parked, so the new one is checked and
    /// then pinned. A generation comparison does not see this: the acknowledgement is
    /// an annotation, and the parked pass already recorded the generation.
    UrlAcknowledged,
    /// The login's Secret changed after the last connect that worked.
    PasswordChanged,
}

impl FreshConnect {
    /// `connected_with` is the Secret revision of the last successful connect
    /// (`status.resolvedCredentialVersion`), `live` the one that would be used now.
    ///
    /// Always [`Self::NotNeeded`] for direct storage: a connect there is one or more
    /// billed requests, and a password that still decrypts the repository did not
    /// change in any way that matters.
    pub(crate) fn decide(
        route: &RepositoryRoute,
        pinned: Option<&ObservedRepositoryId>,
        connected_with: Option<&str>,
        live: Option<&str>,
    ) -> Self {
        match route {
            RepositoryRoute::Direct(_) => Self::NotNeeded,
            RepositoryRoute::Server(server) => {
                if pinned.is_some_and(|pinned| !pinned.is_server_at(server.url())) {
                    Self::UrlAcknowledged
                } else if differ(connected_with, live) {
                    Self::PasswordChanged
                } else {
                    Self::NotNeeded
                }
            }
        }
    }

    /// Whether the connect runs beside the backups like a health probe, instead of
    /// pausing them until it is through.
    ///
    /// Yes for a password: most changes of a Secret are no change of the password, and a
    /// refusal shows after one probe anyway. No for a URL: until the first connect,
    /// nobody has seen the server that the backups would go to.
    pub(crate) fn runs_beside_backups(self) -> bool {
        match self {
            Self::NotNeeded | Self::PasswordChanged => true,
            Self::UrlAcknowledged => false,
        }
    }

    pub(crate) fn needed(self) -> bool {
        match self {
            Self::NotNeeded => false,
            Self::UrlAcknowledged | Self::PasswordChanged => true,
        }
    }
}

/// The settings a bootstrap applies to storage. All off behind a kopia server, where
/// the mover refuses a work spec that has one.
#[derive(Debug, Clone, Copy, PartialEq)]
pub(crate) struct StorageSettings<'a> {
    /// `spec.create` (create-time format knobs).
    pub create: Option<&'a CreateBehavior>,
    /// `spec.parameters`.
    pub parameters: Option<&'a RepositoryParameters>,
    /// `spec.moverDefaults`, for its throttle.
    pub mover_defaults: Option<&'a MoverDefaults>,
    /// Whether the operator runs this repository's maintenance.
    pub maintenance: bool,
}

impl<'a> StorageSettings<'a> {
    pub(crate) fn of<R: RepoObject>(repo: &'a R, route: &RepositoryRoute) -> Self {
        match route {
            RepositoryRoute::Direct(_) => Self {
                create: repo.spec_create(),
                parameters: repo.spec_parameters(),
                mover_defaults: repo.spec_mover_defaults(),
                maintenance: repo.any().maintenance_enabled(),
            },
            RepositoryRoute::Server(_) => Self {
                create: None,
                parameters: None,
                mover_defaults: None,
                maintenance: false,
            },
        }
    }
}

/// The `status.uniqueId` after a connect that worked and reported `observed`.
///
/// **A health probe never moves the pin**, so a backend that somebody else re-initialized
/// at the old location (same password) cannot silently overwrite it. On a kopia server
/// nothing but the acknowledged URL of the spec moves it. A pin that stays although
/// something else was observed is logged.
pub(crate) fn next_unique_id(
    repo: AnyRepository<'_>,
    route: &RepositoryRoute,
    observed: Option<&str>,
    probe_run: bool,
) -> Option<String> {
    let pinned = repo.observed_id();
    let observed = observed.map(str::to_string);
    let kept = match (route, &pinned) {
        (_, None) => None,
        (RepositoryRoute::Direct(_), Some(pinned)) => probe_run.then(|| pinned.to_string()),
        (RepositoryRoute::Server(server), Some(pinned)) => {
            let reached = observed.as_deref().and_then(ObservedRepositoryId::parse);
            let moved = !pinned.is_server_at(server.url())
                && reached.is_some_and(|id| id.is_server_at(server.url()))
                && server_url_change_acknowledged(repo.meta().annotations.as_ref(), server.url());
            (probe_run || !moved).then(|| pinned.to_string())
        }
    };
    match kept {
        None => observed,
        Some(pinned) => {
            if observed.as_ref() != Some(&pinned) {
                tracing::warn!(
                    repo = %repo.name(), pinned, ?observed,
                    "a connect found a different repository at the backend; keeping the recorded uniqueId"
                );
            }
            Some(pinned)
        }
    }
}
